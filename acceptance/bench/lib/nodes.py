"""Starting and stopping geth-compatible nodes for W3/W5/W6 (127.0.0.1 only)."""
import json
import os
import shutil
import subprocess
import time

from common import Timed, clean_env, free_port, wait_rpc, RPC

ENGINE_NS = {"clique": "clique", "ibft": "istanbul", "qbft": "istanbul", "raft": "raft"}
GENESIS = {"clique": "genesis-clique.json", "ibft": "genesis-ibft1.json", "qbft": "genesis-qbft1.json",
           "raft": "genesis-raft.json", "qbft4": "genesis-qbft4.json", "raft4": "genesis-raft.json"}


def write_toml(path, p2p_port):
    # `--port` alone makes geth listen on all interfaces (":port"); the TOML ListenAddr is the
    # only way to bind the p2p listener to 127.0.0.1 in this version.
    with open(path, "w") as f:
        f.write("[Node.P2P]\n")
        f.write(f'ListenAddr = "127.0.0.1:{p2p_port}"\n')
        f.write("NoDiscovery = true\n")
        f.write("DiscoveryV5 = false\n")


def enode(pubkey, p2p_port, raft_port=None):
    u = f"enode://{pubkey}@127.0.0.1:{p2p_port}?discport=0"
    if raft_port:
        u += f"&raftport={raft_port}"
    return u


class Node:
    def __init__(self, geth, inputs, workdir, engine, index=0, name=None):
        self.geth, self.inputs, self.engine, self.index = geth, inputs, engine, index
        self.name = name or f"node{index}"
        self.workdir = workdir
        self.datadir = os.path.join(workdir, self.name + "-data")
        self.http_port = free_port()
        self.p2p_port = free_port()
        self.raft_port = free_port() if engine.startswith("raft") else None
        self.toml = os.path.join(workdir, self.name + ".toml")
        self.proc = None
        keys = json.load(open(os.path.join(inputs, "keys.json")))
        self.pubkey = keys["nodes"][index]["pubkey"]
        self.address = keys["nodes"][index]["address"]

    def enode(self):
        return enode(self.pubkey, self.p2p_port, self.raft_port)

    def init(self, static_enodes=None):
        """geth init (returns the timed result) and datadir preparation. Not part of the measured run."""
        if os.path.exists(self.datadir):
            shutil.rmtree(self.datadir)
        os.makedirs(self.datadir)
        genesis = os.path.join(self.inputs, GENESIS[self.engine])
        t = Timed(self.name + "-init", [self.geth, "--datadir", self.datadir, "init", genesis], self.workdir)
        r = t.wait(timeout=300)
        os.makedirs(os.path.join(self.datadir, "geth"), exist_ok=True)
        shutil.copy(os.path.join(self.inputs, f"nodekey-{self.index}"), os.path.join(self.datadir, "geth", "nodekey"))
        if static_enodes is not None:
            with open(os.path.join(self.datadir, "static-nodes.json"), "w") as f:
                json.dump(static_enodes, f)
        write_toml(self.toml, self.p2p_port)
        return r

    def args(self, extra_api=""):
        ns = ENGINE_NS[self.engine.rstrip("4")]
        api = "admin,eth,net,web3,txpool,debug," + ns + extra_api
        a = [self.geth, "--datadir", self.datadir, "--config", self.toml,
             "--nodiscover", "--nat", "none", "--ipcdisable", "--networkid", "2026",
             "--http", "--http.addr", "127.0.0.1", "--http.port", str(self.http_port), "--http.api", api,
             "--verbosity", "3", "--syncmode", "full", "--nodekey", os.path.join(self.datadir, "geth", "nodekey")]
        e = self.engine
        if e == "clique":
            ks = os.path.join(self.inputs, "keystore")
            a += ["--keystore", ks, "--unlock", self.address, "--password", os.path.join(self.inputs, "password.txt"),
                  "--allow-insecure-unlock", "--mine", "--miner.etherbase", self.address, "--miner.threads", "1"]
        elif e in ("ibft", "qbft", "qbft4"):
            a += ["--mine", "--miner.threads", "1"]
        elif e in ("raft", "raft4"):
            a += ["--raft", "--raftport", str(self.raft_port), "--raftblocktime", "50"]
        return a

    def start(self):
        self.proc = Timed(self.name, self.args(), self.workdir, env=clean_env())
        return self.proc

    def wait_ready(self, timeout=60):
        return wait_rpc(self.http_port, timeout=timeout, proc=self.proc)

    def rpc(self):
        return RPC(self.http_port)

    def stop(self):
        if self.proc is not None:
            return self.proc.stop()
        return None
