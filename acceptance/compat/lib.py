"""Shared pieces of the backward-compatibility harness (python3 stdlib only)."""
import fcntl
import json
import os
import shutil
import signal
import subprocess
import sys
import tarfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "bench", "lib"))
from common import (RPC, SCRATCH, TOOLCHAIN, clean_env, free_port, input_dir,  # noqa: E402
                    sha256_file, wait_rpc)

GO = os.environ.get("GO_GETH_BIN", os.path.join(TOOLCHAIN, "gobin"))
GO_RAFTLO = os.environ.get("GO_RAFTLO_DIR", input_dir("gobin-raftlo"))
GEN = input_dir("inputs/gen1", "COMPAT_GEN")
ARCHIVES = input_dir("datadirs", "COMPAT_ARCHIVES")
# All per-check extracts, nodes and logs go under the writable scratch, never into datadirs
# (which may live in the read-only toolchain).
WORK = os.path.join(SCRATCH, "compat-work")
ARCHIVES_OUT = os.environ.get("COMPAT_ARCHIVES_OUT", os.path.join(SCRATCH, "datadirs"))
PASSWORD = "acceptance"
PTM_KEYS = ["BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo=",   # resident key A
            "QfeDAys9MPDs2XHExtc84jKGHxZg/aj52DTh0vtA3Xc=",   # resident key B (MPS only)
            "1iTZde/ndBHvzhcl7V68x44Vx7pl8nwx9LqnM/AfJUg="]   # remote party C (never resident)


def fixed_ports(spec):
    """Fixed listening ports a spec pins into its datadir (e.g. static-nodes.json for raft)."""
    return sorted({int(spec[k]) for k in ("p2pport", "raftport") if spec.get(k)})


def fixed_port_lock_dir():
    """The shared writable directory for the fixed-port locks. It must be the same for every
    compat check (whatever ACCEPTANCE_SCRATCH is) and for the Rust integration tests that bind
    the same ports (D4-raft's 62149/62150), so the default is a fixed temp location rather than
    the per-run scratch; QUORUM_FIXED_PORT_LOCK_DIR overrides it. It is never the toolchain."""
    d = os.environ.get("QUORUM_FIXED_PORT_LOCK_DIR") or "/tmp/quorum-rs-fixed-port-locks"
    d = os.path.abspath(d)
    tc = os.path.abspath(TOOLCHAIN)
    if d == tc or d.startswith(tc + os.sep):
        raise ValueError(f"fixed-port lock directory {d} is inside the read-only toolchain {tc}")
    os.makedirs(d, exist_ok=True)
    return d


_LOCK_MUTEX = threading.Lock()
_HELD_FIXED_PORTS = {}   # port -> [file, reference count]


def _lock_one(path):
    f = open(path, "a+")
    try:
        while True:
            try:
                fcntl.flock(f.fileno(), fcntl.LOCK_EX)
                return f
            except InterruptedError:
                continue
    except BaseException:
        f.close()
        raise


def lock_fixed_ports(ports):
    """Blocking exclusive flocks for `ports` in sorted order; held until `release_fixed_ports`.
    Re-entrant inside one process: a port this process already holds only gains a reference,
    so a driver that locks a whole check and the GethProc nodes it starts (or nested calls)
    never blocks on itself. Shared with the Rust tests (crates/raft/tests/common): same
    directory, same files."""
    wanted = sorted(set(int(p) for p in ports))
    with _LOCK_MUTEX:
        taken = []
        try:
            locks = fixed_port_lock_dir()
            for port in wanted:
                cur = _HELD_FIXED_PORTS.get(port)
                if cur is not None:
                    cur[1] += 1
                    taken.append((port, False))
                    continue
                f = _lock_one(os.path.join(locks, f"port-{port}.lock"))
                _HELD_FIXED_PORTS[port] = [f, 1]
                taken.append((port, True))
        except BaseException:
            for port, fresh in reversed(taken):
                cur = _HELD_FIXED_PORTS.get(port)
                if cur is None:
                    continue
                cur[1] -= 1
                if fresh or cur[1] <= 0:
                    cur[0].close()
                    del _HELD_FIXED_PORTS[port]
            raise
    return wanted


def release_fixed_ports(ports):
    """Drop one reference per port acquired by `lock_fixed_ports`; the last reference closes
    the fd and releases the flock."""
    wanted = sorted(set(int(p) for p in ports))
    with _LOCK_MUTEX:
        for port in reversed(wanted):
            cur = _HELD_FIXED_PORTS.get(port)
            if cur is None:
                continue
            cur[1] -= 1
            if cur[1] <= 0:
                cur[0].close()
                del _HELD_FIXED_PORTS[port]


class FixedPortLocks:
    """Context manager that acquires the spec's fixed listening ports before any node starts and
    holds them until exit. Lock files live in the shared writable lock directory, never in the
    toolchain/datadirs; closing the fds releases the locks."""

    def __init__(self, spec):
        self.ports = fixed_ports(spec)
        self._held = False

    def __enter__(self):
        if self.ports:
            lock_fixed_ports(self.ports)
            self._held = True
        return self.ports

    def __exit__(self, exc_type, exc, tb):
        if self._held:
            self._held = False
            release_fixed_ports(self.ports)
        return False


def fixed_port_locks(spec):
    """Blocking exclusive locks for every fixed listening port in the spec, acquired in sorted
    order before any node starts and held until the returned context manager exits."""
    return FixedPortLocks(spec)


def default_path(spec):
    """RPC path for a datadir: MPS nodes have no "private" PSI, so every call names one (PS1 by
    default; a PTM key's own PSI when sending from it)."""
    return "/?PSI=PS1" if spec.get("mps") else "/"


def psi_path_for_key(spec, ptm_key):
    if not spec.get("mps"):
        return "/"
    return "/?PSI=PS1" if ptm_key == PTM_KEYS[0] else "/?PSI=PS2"


def keys():
    return json.load(open(os.path.join(GEN, "keys.json")))


def env_for(spec):
    e = clean_env()
    if spec.get("ptm"):
        e.pop("PRIVATE_CONFIG", None)   # use --ptm.url instead of the "ignore" default of the harness
    return e


def write_toml(path, p2p_port):
    with open(path, "w") as f:
        f.write(f'[Node.P2P]\nListenAddr = "127.0.0.1:{p2p_port}"\nNoDiscovery = true\nDiscoveryV5 = false\n')


class PTM:
    """The mock PTM, serving the store that belongs to a datadir."""

    def __init__(self, store, log, mps=False):
        self.port = free_port()
        args = [sys.executable, os.path.join(HERE, "mock_ptm.py"), "--port", str(self.port), "--store", store, "--log", log]
        if mps:
            # Tessera sends resident group ids base64-encoded; geth decodes them into the PSI
            # (core/private_state_manager.go), so PSI "PS1" travels as "UFMx"
            groups = [{"type": "RESIDENT", "name": "PS1", "privacyGroupId": "UFMx", "description": "", "from": "", "members": [PTM_KEYS[0]]},
                      {"type": "RESIDENT", "name": "PS2", "privacyGroupId": "UFMy", "description": "", "from": "", "members": [PTM_KEYS[1]]}]
            args += ["--keys", ",".join(PTM_KEYS[:2]), "--groups", json.dumps(groups)]
        else:
            args += ["--keys", PTM_KEYS[0]]
        self.proc = subprocess.Popen(args, stdout=subprocess.DEVNULL, stderr=open(log + ".stderr", "a"))
        deadline = time.time() + 10
        import urllib.request
        while time.time() < deadline:
            try:
                urllib.request.urlopen(f"http://127.0.0.1:{self.port}/upcheck", timeout=1).read()
                return
            except Exception:
                time.sleep(0.1)
        raise RuntimeError("mock ptm did not start")

    def url(self):
        return f"http://127.0.0.1:{self.port}"

    def stop(self):
        self.proc.terminate()
        try:
            self.proc.wait(10)
        except subprocess.TimeoutExpired:
            self.proc.kill()


class GethProc:
    """A geth(-compatible) node on a datadir, 127.0.0.1 only. mode: 'static' (no block production)
    or 'mine' (produce blocks with the spec's engine)."""

    def __init__(self, geth, spec, datadir, workdir, mode, ptm=None, extra=None, name="node"):
        self.geth, self.spec, self.datadir, self.mode = geth, spec, datadir, mode
        os.makedirs(workdir, exist_ok=True)
        self.http = free_port()
        self.p2p = spec.get("p2pport") or free_port()
        self.toml = os.path.join(workdir, name + ".toml")
        write_toml(self.toml, self.p2p)
        self.log = os.path.join(workdir, name + ".log")
        k = keys()
        a = [geth, "--datadir", datadir, "--config", self.toml, "--nodiscover", "--nat", "none", "--ipcdisable",
             "--networkid", "2026", "--syncmode", "full", "--http", "--http.addr", "127.0.0.1", "--http.port", str(self.http),
             "--http.api", spec["api"], "--allow-insecure-unlock", "--verbosity", "3"]
        a += spec.get("flags", [])
        if spec["engine"] == "raft":
            # the raft port is part of the node's identity in static-nodes.json, so it is fixed per datadir
            a += ["--raft", "--raftport", str(spec["raftport"]), "--raftblocktime", "50"]
        if ptm is not None:
            a += ["--ptm.url", ptm.url(), "--ptm.timeout", "5"]
        if mode == "mine":
            if spec["engine"] == "clique":
                a += ["--mine", "--miner.threads", "1", "--miner.etherbase", k["nodes"][0]["address"],
                      "--unlock", k["nodes"][0]["address"], "--password", os.path.join(workdir, "pw.txt")]
            elif spec["engine"] in ("qbft", "ibft"):
                a += ["--mine", "--miner.threads", "1"]
        with open(os.path.join(workdir, "pw.txt"), "w") as f:
            f.write(PASSWORD + "\n")
        a += extra or []
        self.args = a
        # Every launcher (check.py, compat_replay.py, go_reopen.py, the smoke scripts) starts its
        # nodes through GethProc, so taking the spec's fixed listening ports here serializes them
        # all; in check.py the nested whole-check lock is re-entrant and just adds a reference.
        self._port_locks = FixedPortLocks(spec)
        self._port_locks.__enter__()
        try:
            self.proc = subprocess.Popen(a, stdout=subprocess.DEVNULL, stderr=open(self.log, "ab"), env=env_for(spec))
        except BaseException:
            self._port_locks.__exit__(None, None, None)
            self._port_locks = None
            raise

    def ready(self, timeout=180):
        return wait_rpc(self.http, timeout=timeout, proc=type("P", (), {"alive": lambda s: self.proc.poll() is None})())

    def rpc(self, path=None):
        return RPC(self.http, timeout=120, path=path or default_path(self.spec))

    def stop(self, kill=False, grace=120):
        try:
            if self.proc.poll() is not None:
                return self.proc.returncode
            self.proc.send_signal(signal.SIGKILL if kill else signal.SIGINT)
            try:
                return self.proc.wait(grace)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                return self.proc.wait()
        finally:
            self._release_ports()

    def _release_ports(self):
        locks = getattr(self, "_port_locks", None)
        if locks is not None:
            self._port_locks = None
            locks.__exit__(None, None, None)


def run(cmd, spec=None, timeout=3600):
    p = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env_for(spec or {}), timeout=timeout)
    return p.returncode, p.stdout.decode(errors="replace")


def archive(src_dir, name):
    os.makedirs(ARCHIVES_OUT, exist_ok=True)
    out = os.path.join(ARCHIVES_OUT, name + ".tar.gz")
    with tarfile.open(out, "w:gz") as t:
        t.add(src_dir, arcname=name)
    return out, sha256_file(out)


def extract(archive_path, dest):
    if os.path.exists(dest):
        shutil.rmtree(dest)
    os.makedirs(dest)
    with tarfile.open(archive_path) as t:
        t.extractall(dest)
    name = os.listdir(dest)[0]
    return os.path.join(dest, name)
