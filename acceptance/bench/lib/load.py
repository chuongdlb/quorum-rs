"""JSON-RPC load for W5/W6 and the timestamp-independent functional digest."""
import json
import threading
import time

from common import RPC, digest


def load_txs(path, limit=None):
    txs = [json.loads(l) for l in open(path)]
    return txs[:limit] if limit else txs


class Pacer:
    def __init__(self, rate):
        self.interval = 1.0 / rate
        self.next = time.time()

    def wait(self):
        now = time.time()
        if self.next > now:
            time.sleep(self.next - now)
        self.next += self.interval


def run_load(ports, txs, tx_rate, call_rate, logs_rate, keys):
    """Send `txs` (in file order, sender s -> ports[s % len(ports)]) at `tx_rate` tx/s in total,
    with eth_call and eth_getLogs readers running at fixed rates until the last tx is sent."""
    stats = {"sent": 0, "send_errors": [], "calls": 0, "call_errors": [], "logs": 0, "logs_errors": []}
    lock = threading.Lock()
    done = threading.Event()
    per_port = {p: [] for p in ports}
    for t in txs:
        per_port[ports[t["sender"] % len(ports)]].append(t)

    def sender(port, mine):
        rpc = RPC(port)
        pacer = Pacer(tx_rate / len(ports))
        for t in mine:
            pacer.wait()
            try:
                r = rpc.call_raw("eth_sendRawTransaction", [t["raw"]])
                err = r.get("error")
                if err is None and r.get("result", "").lower() != t["hash"].lower():
                    err = {"unexpected_hash": r.get("result")}
            except Exception as e:  # transport error
                err = {"exception": str(e)}
            with lock:
                stats["sent"] += 1
                if err:
                    stats["send_errors"].append({"hash": t["hash"], "error": err})

    counter = keys["counter"]
    senders = [s["address"] for s in keys["senders"]]

    def caller():
        rpc = RPC(ports[0])
        pacer = Pacer(call_rate)
        i = 0
        while not done.is_set():
            pacer.wait()
            data = "0x" + senders[i % len(senders)][2:].lower().rjust(64, "0")
            try:
                r = rpc.call_raw("eth_call", [{"to": counter, "data": data}, "latest"])
                err = r.get("error")
            except Exception as e:
                err = {"exception": str(e)}
            with lock:
                stats["calls"] += 1
                if err:
                    stats["call_errors"].append(err)
            i += 1

    def logger():
        rpc = RPC(ports[-1])
        pacer = Pacer(logs_rate)
        while not done.is_set():
            pacer.wait()
            try:
                head = int(rpc.call("eth_blockNumber"), 16)
                r = rpc.call_raw("eth_getLogs", [{"fromBlock": hex(max(0, head - 20)), "toBlock": hex(head), "address": counter}])
                err = r.get("error")
            except Exception as e:
                err = {"exception": str(e)}
            with lock:
                stats["logs"] += 1
                if err:
                    stats["logs_errors"].append(err)

    threads = [threading.Thread(target=sender, args=(p, per_port[p])) for p in ports]
    readers = [threading.Thread(target=caller), threading.Thread(target=logger)]
    t0 = time.time()
    for th in threads + readers:
        th.start()
    for th in threads:
        th.join()
    done.set()
    for th in readers:
        th.join()
    stats["load_seconds"] = round(time.time() - t0, 3)
    # keep the record small: first 20 errors of each kind, plus counts
    for k in ("send_errors", "call_errors", "logs_errors"):
        stats[k + "_count"] = len(stats[k])
        stats[k] = stats[k][:20]
    return stats


def wait_mined(port, txs, timeout=600):
    """Wait until every tx has a receipt (checks the last nonce of every sender first)."""
    rpc = RPC(port)
    last = {}
    for t in txs:
        last[t["sender"]] = t
    deadline = time.time() + timeout
    pending = list(last.values())
    while pending and time.time() < deadline:
        pending = [t for t in pending if rpc.call("eth_getTransactionReceipt", t["hash"]) is None]
        if pending:
            time.sleep(0.5)
    return not pending


def functional_digest(port, txs, keys, root_deterministic=True):
    """Digest of everything that must not depend on timing: per-tx receipts without block
    fields, final state root, contract reads, and all COUNTER logs without block fields."""
    rpc = RPC(port, timeout=120)
    receipts = []
    missing = 0
    max_block = 0
    for t in txs:
        r = rpc.call("eth_getTransactionReceipt", t["hash"])
        if r is None:
            missing += 1
            continue
        max_block = max(max_block, int(r["blockNumber"], 16))
        receipts.append({
            "hash": t["hash"], "status": r.get("status"), "gasUsed": r.get("gasUsed"),
            "contractAddress": r.get("contractAddress"), "from": r.get("from"), "to": r.get("to"),
            "logs": [{"address": l["address"], "topics": l["topics"], "data": l["data"]} for l in r.get("logs", [])],
            "logsBloom": r.get("logsBloom"),
        })
    receipts.sort(key=lambda x: x["hash"])
    head = rpc.call("eth_getBlockByNumber", "latest", False)
    # State root of the block that contains the last transaction and of the head: with zero gas
    # price and no block reward both must equal the deterministic post-state root.
    last_root = rpc.call("eth_getBlockByNumber", hex(max_block), False)["stateRoot"] if max_block else None
    counter = keys["counter"]
    reads = {}
    for s in keys["senders"]:
        data = "0x" + s["address"][2:].lower().rjust(64, "0")
        reads["counter:" + s["address"]] = rpc.call("eth_call", {"to": counter, "data": data}, "latest")
        reads["balance:" + s["address"]] = rpc.call("eth_getBalance", s["address"], "latest")
        reads["nonce:" + s["address"]] = rpc.call("eth_getTransactionCount", s["address"], "latest")
    logs = rpc.call("eth_getLogs", {"fromBlock": "0x0", "toBlock": "latest", "address": counter})
    # block number/hash, tx index and log index depend on block packing; drop them
    norm_logs = sorted((l["transactionHash"], l["address"], tuple(l["topics"]), l["data"]) for l in logs)
    if not root_deterministic:
        # storage roots of the two fixed contracts replace the state root (trie-level check that
        # does not depend on block packing); with a deterministic root they are implied by it
        for name in ("counter", "heavy"):
            reads["storageHash:" + name] = rpc.call("eth_getProof", keys[name], [], "latest")["storageHash"]
        # raft credits an ethash block reward to the minter for every block
        # (raft/minter.go:344), so the state root depends on how txs were packed into blocks.
        last_root = head_root = "excluded: raft block rewards depend on block count"
    else:
        head_root = head["stateRoot"]
    detail = {
        "missing_receipts": missing,
        "receipts_digest": digest(receipts),
        "state_root_after_last_tx": last_root,
        "head_state_root": head_root,
        "reads": reads,
        "counter_logs_digest": digest(norm_logs),
        "counter_logs": len(norm_logs),
        "receipt_status_counts": {s: sum(1 for r in receipts if r["status"] == s) for s in ("0x0", "0x1")},
    }
    return detail, {"head_number": int(head["number"], 16), "max_tx_block": max_block}
