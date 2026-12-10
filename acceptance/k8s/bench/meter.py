#!/usr/bin/env python3
"""Meter sidecar for one node pod (AKS/compose footprint bench, CRITERIA §3.5). Stdlib only.

The pod has two containers: `node` (the image under test, running supervisor.sh) and `meter`
(this file). They share the PID namespace (k8s `shareProcessNamespace: true`, compose
`pid: service:<node>`) and a `/work` volume, and run as the same uid. The meter does all the
work that is not the node's own: it fetches inputs, writes job scripts, resolves peers, signals
geth and reads the node container's cgroup. Its own CPU and memory are in its own container's
cgroup, never in the node's.

The node container's cgroup v2 files are read through /proc/<supervisor pid>/root/sys/fs/cgroup,
i.e. the node container's own view of its cgroup (cgroup namespace). Readings:
  cpu.stat usage_usec, nr_throttled, throttled_usec  -> CPU over a window (end - start)
  memory.stat anon + kernel                          -> the memory verdict figure: what the
                                                        process allocates, without page cache;
                                                        sampled 5 Hz, peak over the window
  memory.stat file                                   -> page cache, reported separately
  memory.current, inactive_file                      -> working set = current - inactive_file
                                                        (the kubelet's definition), information
  memory.peak (kernel >= 5.19)                       -> lifetime peak, information only
  memory.events oom_kill                             -> invalidates a run
  /proc/<geth pid>/status VmHWM                      -> peak RSS of the geth process (as
                                                        /usr/bin/time's maxrss), information

HTTP API (JSON), port $METER_PORT (default 9100):
  GET  /health                 supervisor pid, cgroup readable, kernel files present
  POST /fetch {files:[rel]}    copy hub inputs/<rel> to /work/inputs/<rel> (once)
  POST /static {path, peers:[{pubkey,host,port}]}  resolve hosts, write static-nodes.json
  POST /job {id, script}       write /work/jobs/<id>.sh and start it through the supervisor
  GET  /job/<id>               {exit, log_tail}
  POST /stop {timeout}         SIGINT every geth process, SIGKILL after timeout
  GET  /sha256?path=rel        sha256 and size of /work/<rel>
  POST /window/start           start a measurement window (resets the sampled peaks)
  POST /window/end             end it: cpu_s, throttling, peaks, oom kills
"""
import hashlib
import json
import os
import signal
import socket
import threading
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

WORK = os.environ.get("WORK", "/work")
HUB = os.environ.get("HUB_URL", "http://hub:9200")
PORT = int(os.environ.get("METER_PORT", "9100"))
SAMPLE_HZ = float(os.environ.get("METER_SAMPLE_HZ", "5"))


def sup_pid():
    try:
        return int(open(os.path.join(WORK, "supervisor.pid")).read().strip())
    except Exception:
        return None


def cg(name):
    p = sup_pid()
    if p is None:
        return None
    try:
        return open(f"/proc/{p}/root/sys/fs/cgroup/{name}").read()
    except Exception:
        return None


def kv(text):
    out = {}
    for line in (text or "").splitlines():
        parts = line.split()
        if len(parts) == 2:
            try:
                out[parts[0]] = int(parts[1])
            except ValueError:
                pass
    return out


def geth_pids():
    out = []
    for d in os.listdir("/proc"):
        if d.isdigit():
            try:
                if open(f"/proc/{d}/comm").read().strip() == "geth":
                    out.append(int(d))
            except Exception:
                pass
    return out


def vmhwm(pid):
    try:
        for line in open(f"/proc/{pid}/status"):
            if line.startswith("VmHWM:"):
                return int(line.split()[1]) * 1024
    except Exception:
        return None
    return None


class State:
    lock = threading.Lock()
    window = None          # dict while a window is open


KERNEL_PARTS = ("kernel_stack", "pagetables", "percpu", "sock", "slab_unreclaimable", "slab_reclaimable", "vmalloc")


def mem_now():
    """memory.current, working set, anon+kernel (the verdict figure, CRITERIA §3.5) and file"""
    cur = cg("memory.current")
    st = kv(cg("memory.stat"))
    cur = int(cur) if cur and cur.strip().isdigit() else None
    ws = cur - st.get("inactive_file", 0) if cur is not None else None
    kernel = st["kernel"] if "kernel" in st else sum(st.get(k, 0) for k in KERNEL_PARTS)
    return cur, ws, st.get("anon", 0) + kernel, st.get("file", 0)


def sampler():
    period = 1.0 / SAMPLE_HZ
    while True:
        time.sleep(period)
        with State.lock:
            w = State.window
            if not w:
                continue
            cur, ws, ak, fl = mem_now()
            if cur is not None:
                w["current_peak"] = max(w["current_peak"], cur)
                w["ws_peak"] = max(w["ws_peak"], ws)
                w["ak_peak"] = max(w["ak_peak"], ak)
                w["file_peak"] = max(w["file_peak"], fl)
                w["samples"] += 1
            for p in geth_pids():
                h = vmhwm(p)
                if h:
                    w["vmhwm"][p] = max(w["vmhwm"].get(p, 0), h)


def cpu_now():
    s = kv(cg("cpu.stat"))
    return s.get("usage_usec"), s.get("nr_throttled", 0), s.get("throttled_usec", 0)


def window_start():
    u, nt, tu = cpu_now()
    if u is None:
        raise RuntimeError("cgroup cpu.stat not readable through /proc/<supervisor>/root")
    cur, ws, ak, fl = mem_now()
    with State.lock:
        State.window = {"t0": time.time(), "usage0": u, "thr0": nt, "thru0": tu, "current_peak": cur or 0, "ws_peak": ws or 0,
                        "ak_peak": ak, "file_peak": fl, "samples": 1, "vmhwm": {},
                        "oom0": kv(cg("memory.events")).get("oom_kill", 0)}
    return {"usage_usec": u}


def window_end():
    u, nt, tu = cpu_now()
    cur, ws, ak, fl = mem_now()
    for p in geth_pids():
        h = vmhwm(p)
        if h and State.window:
            State.window["vmhwm"][p] = max(State.window["vmhwm"].get(p, 0), h)
    with State.lock:
        w, State.window = State.window, None
    if not w:
        raise RuntimeError("no window open")
    peak = cg("memory.peak")
    return {
        "seconds": round(time.time() - w["t0"], 3),
        "cpu_s": round((u - w["usage0"]) / 1e6, 4),
        "nr_throttled": nt - w["thr0"],
        "throttled_s": round((tu - w["thru0"]) / 1e6, 4),
        "working_set_peak_bytes": max(w["ws_peak"], ws or 0),
        "memory_current_peak_bytes": max(w["current_peak"], cur or 0),
        "anon_kernel_peak_bytes": max(w["ak_peak"], ak),
        "file_cache_peak_bytes": max(w["file_peak"], fl),
        "memory_peak_lifetime_bytes": int(peak) if peak and peak.strip().isdigit() else None,
        "geth_vmhwm_bytes": max(w["vmhwm"].values()) if w["vmhwm"] else None,
        "oom_kills": kv(cg("memory.events")).get("oom_kill", 0) - w["oom0"],
        "samples": w["samples"],
    }


def fetch(files):
    got = []
    for rel in files:
        dst = os.path.join(WORK, "inputs", rel)
        if os.path.exists(dst):
            continue
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        with urllib.request.urlopen(f"{HUB}/inputs/{rel}", timeout=120) as r, open(dst + ".part", "wb") as f:
            while True:
                b = r.read(1 << 20)
                if not b:
                    break
                f.write(b)
        os.chmod(dst + ".part", 0o600)
        os.rename(dst + ".part", dst)
        got.append(rel)
    return got


def write_static(path, peers):
    enodes = []
    for p in peers:
        ip = socket.gethostbyname(p["host"])
        q = "?discport=0" + (f"&raftport={p['raftport']}" if p.get("raftport") else "")
        enodes.append(f"enode://{p['pubkey'].removeprefix('0x')}@{ip}:{p['port']}{q}")
    dst = os.path.join(WORK, path)
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    with open(dst, "w") as f:
        json.dump(enodes, f)
    return enodes


def start_job(jid, script):
    os.makedirs(os.path.join(WORK, "jobs"), exist_ok=True)
    for ext in (".exit", ".log"):
        try:
            os.remove(os.path.join(WORK, "jobs", jid + ext))
        except FileNotFoundError:
            pass
    with open(os.path.join(WORK, "jobs", jid + ".sh"), "w") as f:
        f.write(script)
    with open(os.path.join(WORK, "ctl"), "w") as f:   # blocks until the supervisor reads
        f.write(f"run {jid}\n")


def job_status(jid):
    base = os.path.join(WORK, "jobs", jid)
    ex = None
    if os.path.exists(base + ".exit"):
        ex = int(open(base + ".exit").read().strip() or "-1")
    tail = ""
    if os.path.exists(base + ".log"):
        with open(base + ".log", "rb") as f:
            f.seek(0, 2)
            n = f.tell()
            f.seek(max(0, n - 3000))
            tail = f.read().decode(errors="replace")
    return {"exit": ex, "log_tail": tail}


def stop(timeout):
    pids = geth_pids()
    for p in pids:
        try:
            os.kill(p, signal.SIGINT)
        except ProcessLookupError:
            pass
    end = time.time() + timeout
    while time.time() < end and any(os.path.exists(f"/proc/{p}") for p in pids):
        time.sleep(0.2)
    killed = []
    for p in pids:
        if os.path.exists(f"/proc/{p}"):
            os.kill(p, signal.SIGKILL)
            killed.append(p)
    return {"stopped": pids, "killed": killed}


class H(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def reply(self, code, obj):
        b = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)

    def body(self):
        n = int(self.headers.get("Content-Length") or 0)
        return json.loads(self.rfile.read(n) or b"{}")

    def do_GET(self):
        try:
            if self.path == "/health":
                files = {n: cg(n) is not None for n in ("cpu.stat", "memory.current", "memory.stat", "memory.peak", "memory.events")}
                return self.reply(200, {"supervisor_pid": sup_pid(), "cgroup": files, "geth_pids": geth_pids(),
                                        "ok": sup_pid() is not None and files["cpu.stat"] and files["memory.current"]})
            if self.path.startswith("/job/"):
                return self.reply(200, job_status(self.path[5:]))
            if self.path.startswith("/sha256?path="):
                p = os.path.join(WORK, self.path.split("=", 1)[1])
                h = hashlib.sha256()
                with open(p, "rb") as f:
                    for b in iter(lambda: f.read(1 << 20), b""):
                        h.update(b)
                return self.reply(200, {"sha256": h.hexdigest(), "size": os.path.getsize(p)})
            self.reply(404, {"error": "unknown path"})
        except Exception as e:
            self.reply(500, {"error": repr(e)})

    def do_POST(self):
        try:
            b = self.body()
            if self.path == "/fetch":
                return self.reply(200, {"fetched": fetch(b["files"])})
            if self.path == "/static":
                return self.reply(200, {"enodes": write_static(b["path"], b["peers"])})
            if self.path == "/job":
                start_job(b["id"], b["script"])
                return self.reply(200, {"started": b["id"]})
            if self.path == "/stop":
                return self.reply(200, stop(float(b.get("timeout", 60))))
            if self.path == "/window/start":
                return self.reply(200, window_start())
            if self.path == "/window/end":
                return self.reply(200, window_end())
            self.reply(404, {"error": "unknown path"})
        except Exception as e:
            self.reply(500, {"error": repr(e)})


def main():
    threading.Thread(target=sampler, daemon=True).start()
    ThreadingHTTPServer(("0.0.0.0", PORT), H).serve_forever()


if __name__ == "__main__":
    main()
