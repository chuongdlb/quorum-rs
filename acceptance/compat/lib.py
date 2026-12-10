"""Shared pieces of the backward-compatibility harness (python3 stdlib only)."""
import json
import os
import shutil
import signal
import subprocess
import sys
import tarfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "bench", "lib"))
from common import RPC, SCRATCH, clean_env, free_port, sha256_file, wait_rpc  # noqa: E402

GO = "/Users/henry/source/quorum-rs-toolchain/gobin"
GO_RAFTLO = os.path.join(SCRATCH, "gobin-raftlo")
GEN = os.path.join(SCRATCH, "inputs", "gen1")
ARCHIVES = os.path.join(SCRATCH, "datadirs")
PASSWORD = "acceptance"
PTM_KEYS = ["BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo=",   # resident key A
            "QfeDAys9MPDs2XHExtc84jKGHxZg/aj52DTh0vtA3Xc=",   # resident key B (MPS only)
            "1iTZde/ndBHvzhcl7V68x44Vx7pl8nwx9LqnM/AfJUg="]   # remote party C (never resident)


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
        self.proc = subprocess.Popen(a, stdout=subprocess.DEVNULL, stderr=open(self.log, "ab"), env=env_for(spec))

    def ready(self, timeout=180):
        return wait_rpc(self.http, timeout=timeout, proc=type("P", (), {"alive": lambda s: self.proc.poll() is None})())

    def rpc(self, path=None):
        return RPC(self.http, timeout=120, path=path or default_path(self.spec))

    def stop(self, kill=False, grace=120):
        if self.proc.poll() is not None:
            return self.proc.returncode
        self.proc.send_signal(signal.SIGKILL if kill else signal.SIGINT)
        try:
            return self.proc.wait(grace)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            return self.proc.wait()


def run(cmd, spec=None, timeout=3600):
    p = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env_for(spec or {}), timeout=timeout)
    return p.returncode, p.stdout.decode(errors="replace")


def archive(src_dir, name):
    os.makedirs(ARCHIVES, exist_ok=True)
    out = os.path.join(ARCHIVES, name + ".tar.gz")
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
