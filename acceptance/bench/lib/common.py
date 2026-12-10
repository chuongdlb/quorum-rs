"""Shared helpers for the acceptance benchmarks (python3 3.9 stdlib only)."""
import hashlib
import http.client
import json
import os
import re
import signal
import socket
import subprocess
import threading
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))           # acceptance/bench
ACCEPTANCE = os.path.dirname(ROOT)
SCRATCH = os.environ.get("ACCEPTANCE_SCRATCH", "/Users/henry/source/quorum-rs-toolchain/scratch/auditor")
FIXTURES = os.environ.get("ETHEREUM_TESTS", "/Users/henry/source/quorum-rs-toolchain/ethereum-tests")
FAKE_HOME = os.path.join(SCRATCH, "fakehome")

# Environment variables that change Go runtime behaviour; the harness never passes them on.
SCRUB = ("GOGC", "GOMEMLIMIT", "GODEBUG", "GOMAXPROCS", "GOTRACEBACK", "GOFLAGS",
         "RUST_LOG", "RUST_BACKTRACE", "MALLOC_CONF", "_RJEM_MALLOC_CONF", "ETHEREUM_SOCKET")


def clean_env(extra=None):
    env = {k: v for k, v in os.environ.items() if k not in SCRUB}
    os.makedirs(FAKE_HOME, exist_ok=True)
    env["HOME"] = FAKE_HOME
    env["PRIVATE_CONFIG"] = "ignore"
    if extra:
        env.update(extra)
    return env


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def canon(obj):
    return json.dumps(obj, sort_keys=True, separators=(",", ":"))


def digest(obj):
    return hashlib.sha256(canon(obj).encode()).hexdigest()


def free_port():
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def loadavg():
    try:
        out = subprocess.run(["sysctl", "-n", "vm.loadavg"], stdout=subprocess.PIPE, timeout=5).stdout.decode()
        return [float(x) for x in out.strip("{} \n").split()[:3]]
    except Exception:
        return None


def top_procs(n=5):
    """Top CPU consumers right now (excluding ourselves), for the noise record."""
    try:
        out = subprocess.run(["ps", "-Ao", "pid=,pcpu=,rss=,comm="], stdout=subprocess.PIPE, timeout=10).stdout.decode()
    except Exception:
        return []
    rows = []
    for line in out.splitlines():
        parts = line.split(None, 3)
        if len(parts) < 4:
            continue
        try:
            rows.append({"pid": int(parts[0]), "pcpu": float(parts[1]), "rss_kb": int(parts[2]), "comm": parts[3][-60:]})
        except ValueError:
            pass
    rows.sort(key=lambda r: -r["pcpu"])
    return [r for r in rows if r["pid"] != os.getpid()][:n]


TIME_FIELDS = {
    "maximum resident set size": "max_rss_bytes",
    "peak memory footprint": "peak_footprint_bytes",
    "instructions retired": "instructions",
}


def parse_time_l(path):
    """Parse the output of macOS `/usr/bin/time -l -o path`."""
    res = {}
    with open(path) as f:
        text = f.read()
    m = re.search(r"([\d.]+) real\s+([\d.]+) user\s+([\d.]+) sys", text)
    if m:
        res["wall_s"], res["user_s"], res["sys_s"] = float(m.group(1)), float(m.group(2)), float(m.group(3))
    for line in text.splitlines():
        line = line.strip()
        m = re.match(r"^(\d+)\s+(.*)$", line)
        if m and m.group(2) in TIME_FIELDS:
            res[TIME_FIELDS[m.group(2)]] = int(m.group(1))
    m = re.search(r"Command exited with non-zero status (\d+)", text)
    if m:
        res["time_reported_status"] = int(m.group(1))
    return res


class Timed:
    """A process run as the direct child of /usr/bin/time -l.

    stop() sends SIGINT to the measured process itself (the child of `time`), so `time` still
    collects the process's own rusage when it exits.
    """

    def __init__(self, name, cmd, workdir, env=None, cwd=None, stdin=None):
        os.makedirs(workdir, exist_ok=True)
        self.name, self.cmd = name, cmd
        self.timefile = os.path.join(workdir, f"{name}.time")
        self.stdout_path = os.path.join(workdir, f"{name}.stdout")
        self.stderr_path = os.path.join(workdir, f"{name}.stderr")
        self._out = open(self.stdout_path, "wb")
        self._err = open(self.stderr_path, "wb")
        self.t0 = time.time()
        self.proc = subprocess.Popen(["/usr/bin/time", "-l", "-o", self.timefile] + cmd,
                                     stdout=self._out, stderr=self._err, env=env or clean_env(),
                                     cwd=cwd, stdin=stdin if stdin is not None else subprocess.DEVNULL)
        self.child_pid = None
        self.result = None

    def _child(self):
        if self.child_pid:
            return self.child_pid
        for _ in range(100):
            out = subprocess.run(["pgrep", "-P", str(self.proc.pid)], stdout=subprocess.PIPE).stdout.decode().split()
            if out:
                self.child_pid = int(out[0])
                return self.child_pid
            if self.proc.poll() is not None:
                return None
            time.sleep(0.05)
        return None

    def wait(self, timeout=None):
        try:
            rc = self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.kill()
            rc = self.proc.wait()
            self._finish(rc, timed_out=True)
            return self.result
        self._finish(rc)
        return self.result

    def stop(self, grace=60):
        """SIGINT the measured process, wait up to `grace` s, then SIGKILL."""
        if self.proc.poll() is None:
            pid = self._child()
            if pid:
                try:
                    os.kill(pid, signal.SIGINT)
                except ProcessLookupError:
                    pass
            try:
                rc = self.proc.wait(timeout=grace)
            except subprocess.TimeoutExpired:
                self.kill()
                rc = self.proc.wait()
                self._finish(rc, killed=True)
                return self.result
            self._finish(rc)
        elif self.result is None:
            self._finish(self.proc.returncode)
        return self.result

    def kill(self):
        pid = self._child()
        for p in (pid, self.proc.pid):
            if p:
                try:
                    os.kill(p, signal.SIGKILL)
                except ProcessLookupError:
                    pass

    def alive(self):
        return self.proc.poll() is None

    def _finish(self, rc, timed_out=False, killed=False):
        self._out.close()
        self._err.close()
        r = {"name": self.name, "cmd": self.cmd, "exit_code": rc, "timed_out": timed_out, "killed": killed}
        try:
            r.update(parse_time_l(self.timefile))
        except FileNotFoundError:
            r["error"] = "no time output"
        if "time_reported_status" in r:
            r["exit_code"] = r["time_reported_status"]
        self.result = r


def run_timed(name, cmd, workdir, timeout=3600, env=None, cwd=None):
    t = Timed(name, cmd, workdir, env=env, cwd=cwd)
    return t.wait(timeout=timeout), t


class RPC:
    """Minimal persistent-connection JSON-RPC client."""

    def __init__(self, port, host="127.0.0.1", timeout=30, path="/"):
        self.host, self.port, self.timeout, self.path = host, port, timeout, path
        self.conn = None
        self.id = 0
        self.lock = threading.Lock()

    def _connect(self):
        self.conn = http.client.HTTPConnection(self.host, self.port, timeout=self.timeout)

    def call_raw(self, method, params):
        with self.lock:
            self.id += 1
            body = json.dumps({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params})
            for attempt in range(2):
                try:
                    if self.conn is None:
                        self._connect()
                    self.conn.request("POST", self.path, body, {"Content-Type": "application/json"})
                    resp = self.conn.getresponse()
                    data = resp.read()
                    return json.loads(data)
                except (http.client.HTTPException, ConnectionError, OSError):
                    self.conn = None
                    if attempt == 1:
                        raise
        return None

    def call(self, method, *params):
        r = self.call_raw(method, list(params))
        if "error" in r:
            raise RuntimeError(f"{method}: {r['error']}")
        return r["result"]


def wait_rpc(port, timeout=60, proc=None):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if proc is not None and not proc.alive():
            return False
        try:
            RPC(port, timeout=2).call("web3_clientVersion")
            return True
        except Exception:
            time.sleep(0.2)
    return False
