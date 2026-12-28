"""Shared helpers for the acceptance benchmarks (python3 3.9 stdlib only)."""
import fcntl
import hashlib
import http.client
import json
import os
import re
import signal
import socket
import subprocess
import tempfile
import sys
import threading
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))           # acceptance/bench
ACCEPTANCE = os.path.dirname(ROOT)
# The toolchain is an input only and may be mounted read-only. All runs/work dirs, generated
# inputs and the Go build cache go to ACCEPTANCE_SCRATCH (default: a writable temp directory).
TOOLCHAIN = os.environ.get("QUORUM_TOOLCHAIN", "/Users/henry/source/quorum-rs-toolchain")
TOOLCHAIN_SCRATCH = os.environ.get("QUORUM_TOOLCHAIN_SCRATCH", os.path.join(TOOLCHAIN, "scratch", "auditor"))
SCRATCH = os.environ.get("ACCEPTANCE_SCRATCH") or os.path.join(tempfile.gettempdir(), "quorum-rs-acceptance")
FIXTURES = os.environ.get("ETHEREUM_TESTS", os.path.join(TOOLCHAIN, "ethereum-tests"))
FAKE_HOME = os.path.join(SCRATCH, "fakehome")


def input_dir(name, env=None):
    """A read-only input directory: explicit env, then the writable scratch (if the user put a
    copy/generated tree there), then the toolchain scratch. Writes never go to the toolchain."""
    if env and os.environ.get(env):
        return os.environ[env]
    for base in (SCRATCH, TOOLCHAIN_SCRATCH):
        p = os.path.join(base, name)
        if os.path.exists(p):
            return p
    return os.path.join(SCRATCH, name)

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


PORT_BASE = 16384
PORT_COUNT = 16384


def _pid_alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def port_lease_dir():
    """The shared writable directory for the dynamic-port leases. It is deliberately independent
    of ACCEPTANCE_SCRATCH so concurrent compat/interop runs with different scratches (and the
    Rust integration tests that call the same allocator) serialize on the same lease file.
    QUORUM_PORT_LEASE_DIR overrides it; it is never inside the read-only toolchain."""
    d = os.environ.get("QUORUM_PORT_LEASE_DIR") or "/tmp/quorum-rs-port-leases"
    d = os.path.abspath(d)
    tc = os.path.abspath(TOOLCHAIN)
    if d == tc or d.startswith(tc + os.sep):
        raise ValueError(f"port lease directory {d} is inside the read-only toolchain {tc}")
    os.makedirs(d, exist_ok=True)
    return d


def free_port(ports_range=None):
    """A TCP port on 127.0.0.1 that no concurrently running harness process is using.

    Parallel compat/interop tests each ask for several ports. bind(0)+close hands out the same
    ephemeral port to two callers before either child binds it, so listen ports come from the
    non-ephemeral range 16384..32767 and leases (port -> pid) are kept in a lock-protected file
    in the shared writable port_lease_dir() (the Rust node test allocator uses the same files).
    Leases of dead processes are dropped on the next allocation and every candidate is
    bind-probed before it is returned. INTEROP_PORTS=LO-HI restricts the range.
    """
    rng = ports_range or os.environ.get("INTEROP_PORTS")
    if rng:
        if isinstance(rng, str):
            lo, hi = map(int, rng.split("-"))
        else:
            lo, hi = rng
        base, count = lo, hi - lo + 1
    else:
        base, count = PORT_BASE, PORT_COUNT
    lease_dir = port_lease_dir()
    lock_path = os.path.join(lease_dir, "port-leases.lock")
    leases_path = os.path.join(lease_dir, "port-leases.json")
    with open(lock_path, "a") as lf:
        fcntl.flock(lf, fcntl.LOCK_EX)
        try:
            try:
                data = json.load(open(leases_path))
            except (OSError, ValueError):
                data = {}
            leases = {}
            for k, pid in data.items():
                try:
                    port, pid = int(k), int(pid)
                except (TypeError, ValueError):
                    continue
                if pid == os.getpid() or _pid_alive(pid):
                    leases[port] = pid
            start = (os.getpid() * 2654435761 + int(time.time() * 1000)) % count
            chosen = None
            for i in range(count):
                port = base + (start + i) % count
                if port in leases:
                    continue
                s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
                try:
                    s.bind(("127.0.0.1", port))
                except OSError:
                    s.close()
                    continue
                s.close()
                chosen = port
                break
            if chosen is None:
                raise RuntimeError(f"no free port in {base}..{base + count - 1}")
            leases[chosen] = os.getpid()
            tmp = leases_path + f".{os.getpid()}.tmp"
            with open(tmp, "w") as f:
                json.dump(leases, f)
            os.replace(tmp, leases_path)
            return chosen
        finally:
            fcntl.flock(lf, fcntl.LOCK_UN)


def parse_loadavg(text):
    """Parse the three load averages from /proc/loadavg or `sysctl -n vm.loadavg`."""
    toks = text.replace("{", " ").replace("}", " ").split()
    vals = []
    for t in toks:
        try:
            vals.append(float(t))
        except ValueError:
            continue
        if len(vals) == 3:
            return vals
    return None


def loadavg():
    """The 1/5/15-minute load averages: /proc/loadavg on Linux, sysctl on macOS."""
    try:
        with open("/proc/loadavg") as f:
            v = parse_loadavg(f.read())
            if v is not None:
                return v
    except OSError:
        pass
    try:
        out = subprocess.run(["sysctl", "-n", "vm.loadavg"], stdout=subprocess.PIPE, timeout=5).stdout.decode()
        return parse_loadavg(out)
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
    m = re.search(r"Command terminated by signal (\d+)", text)
    if m:
        res["terminated_by_signal"] = int(m.group(1))
    return res


def _parse_elapsed(s):
    """GNU time's `Elapsed (wall clock) time`: [hours:]minutes:seconds (e.g. 0:01.23, 1:02:03)."""
    parts = s.strip().split(":")
    try:
        if len(parts) == 3:
            return int(parts[0]) * 3600 + int(parts[1]) * 60 + float(parts[2])
        if len(parts) == 2:
            return int(parts[0]) * 60 + float(parts[1])
        return float(parts[0])
    except (ValueError, IndexError):
        return None


def parse_gnu_time(path):
    """Parse GNU `/usr/bin/time -v -o path` (Linux). RSS is reported in kbytes -> bytes."""
    res = {}
    with open(path, errors="replace") as f:
        text = f.read()
    for line in text.splitlines():
        # GNU time reports a signal death on a separate, colon-less first line and still
        # prints `Exit status: 0`; keep both facts so callers never mistake a crash for success.
        m = re.match(r"^\s*Command terminated by signal (\d+)\s*$", line)
        if m:
            res["terminated_by_signal"] = int(m.group(1))
            continue
        # Values such as the elapsed time contain ':' themselves; every GNU time field is
        # separated from its value by ": " (no key contains that sequence).
        if ": " not in line:
            continue
        key, val = line.split(": ", 1)
        key, val = key.strip(), val.strip()
        try:
            if key == "User time (seconds)":
                res["user_s"] = float(val)
            elif key == "System time (seconds)":
                res["sys_s"] = float(val)
            elif key.startswith("Elapsed (wall clock) time"):
                wall = _parse_elapsed(val)
                if wall is not None:
                    res["wall_s"] = wall
            elif key == "Maximum resident set size (kbytes)":
                res["max_rss_bytes"] = int(val.split()[0]) * 1024
            elif key == "Exit status":
                res["time_reported_status"] = int(val.split()[0])
        except ValueError:
            continue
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
        # GNU time on Linux (`-v`, RSS in KB); BSD time on macOS (`-l`, RSS in bytes).
        time_args = ["/usr/bin/time", "-v", "-o", self.timefile] if sys.platform.startswith("linux") else ["/usr/bin/time", "-l", "-o", self.timefile]
        self.proc = subprocess.Popen(time_args + cmd,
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
            if sys.platform.startswith("linux"):
                r.update(parse_gnu_time(self.timefile))
            else:
                r.update(parse_time_l(self.timefile))
        except FileNotFoundError:
            r["error"] = "no time output"
        if "terminated_by_signal" in r:
            # A signal death is a crash (shell convention 128+N), even though GNU time's
            # `Exit status:` line says 0 for it and the wrapper's own return code is 128+N.
            r["exit_code"] = 128 + r["terminated_by_signal"]
        elif r.get("time_reported_status", 0) != 0:
            r["exit_code"] = r["time_reported_status"]
        # Otherwise keep the real return code of the process/wrapper: a reported status of 0
        # must not overwrite a non-zero return code.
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
