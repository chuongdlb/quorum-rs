"""Adapter for the Go oracle (and any binary with geth's command line).

An adapter maps the harness's abstract node description (`interop/lib.py` NodeSpec) to command
lines. A candidate whose flags differ supplies its own adapter file with the same four
functions; nothing else in the harness knows any flag name. The functions:

  init_cmd(n)          -> argv that creates n.datadir from n.genesis (run once, must exit 0)
  import_cmd(n, rlp)   -> argv that imports an RLP block file into n.datadir (sync rows)
  prepare(n)           -> write whatever files the binary reads from its datadir before start
  start_cmd(n)         -> (argv, env_updates) that starts the node in the foreground

NodeSpec fields an adapter may use (all set by the harness):
  bin, datadir, workdir, genesis, networkid, engine ('clique'|'ibft'|'qbft'|'raft'),
  validator (bool: seal/propose/mint), address, nodekey_file (hex private key), keystore_dir,
  password_file, unlock (bool: unlock `address` for signing txs), http_port, p2p_port,
  raft_port (raft only), static_peers (enode URLs; raft: the ordered cluster list, raft ids
  are positions + 1), raft_join_id (int or None: join an existing raft cluster with this id),
  syncmode ('full'|'snap'), ptm_url (None = no private transaction manager),
  privacy_marker (bool), api (comma-separated namespaces), verbosity,
  qlight_server_port (int or None: serve qlight/65 on 127.0.0.1:<port>),
  qlight_client (None or dict server_enode, server_rpc, psi: run as a qlight client of that server).
"""
import json
import os
import shutil


def init_cmd(n):
    return [n.bin, "--datadir", n.datadir, "init", n.genesis]


def import_cmd(n, rlp):
    return [n.bin, "--datadir", n.datadir, "--networkid", str(n.networkid), "--nousb", "import", rlp]


def _toml(n):
    # `--port` alone listens on all interfaces; ListenAddr in the TOML binds 127.0.0.1.
    path = os.path.join(n.workdir, n.name + ".toml")
    with open(path, "w") as f:
        f.write(f'[Node.P2P]\nListenAddr = "127.0.0.1:{n.p2p_port}"\nNoDiscovery = true\nDiscoveryV5 = false\n')
        if getattr(n, "qlight_server_port", None):
            # the qlight server's own p2p listener; the flag form binds all interfaces
            f.write(f'[Node.QP2P]\nListenAddr = "127.0.0.1:{n.qlight_server_port}"\nNoDiscovery = true\n'
                    'NoDial = true\nMaxPeers = 10\n')
    return path


def prepare(n):
    os.makedirs(os.path.join(n.datadir, "geth"), exist_ok=True)
    shutil.copy(n.nodekey_file, os.path.join(n.datadir, "geth", "nodekey"))
    with open(os.path.join(n.datadir, "static-nodes.json"), "w") as f:
        json.dump(n.static_peers, f)


def start_cmd(n):
    a = [n.bin, "--datadir", n.datadir, "--config", _toml(n), "--nodiscover", "--nat", "none", "--ipcdisable",
         "--nousb", "--networkid", str(n.networkid), "--syncmode", n.syncmode, "--gcmode", "archive",
         "--http", "--http.addr", "127.0.0.1", "--http.port", str(n.http_port), "--http.api", n.api,
         "--nodekey", n.nodekey_file, "--verbosity", str(n.verbosity), "--allow-insecure-unlock"]
    if n.unlock or (n.validator and n.engine == "clique"):
        a += ["--keystore", n.keystore_dir, "--unlock", n.address, "--password", n.password_file]
    if n.engine == "raft":
        a += ["--raft", "--raftport", str(n.raft_port), "--raftblocktime", "50"]
        if n.raft_join_id:
            a += ["--raftjoinexisting", str(n.raft_join_id)]
    elif n.validator:
        a += ["--mine", "--miner.threads", "1", "--miner.etherbase", n.address]
    if getattr(n, "qlight_server_port", None):
        a += ["--qlight.server"]
    qc = getattr(n, "qlight_client", None)
    if qc:
        a += ["--qlight.client", "--qlight.client.serverNode", qc["server_enode"],
              "--qlight.client.serverNodeRPC", qc["server_rpc"], "--qlight.client.psi", qc.get("psi", "private")]
    env = {}
    if n.ptm_url:
        env["PRIVATE_CONFIG"] = None   # remove the harness default "ignore"
        a += ["--ptm.url", n.ptm_url, "--ptm.timeout", "5"]
        if n.privacy_marker:
            a += ["--privacymarker.enable"]
    return a, env
