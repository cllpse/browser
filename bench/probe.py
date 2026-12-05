#!/usr/bin/env python3
"""Launch a browser on bench/probe.html and measure it.

usage: bench/probe.py <name> <ours|chrome> [--fullscreen] [--scroll S] [--tabs N] [--url U]... [--env K=V]... [--keep]
       bench/probe.py --report bench/out/probe-<name>.json

Build first (`cargo build --release`). Serves this directory on
127.0.0.1:8765 while it runs, unless something already listens there. Writes
the browser's log and the results to bench/out/ (or $PROBE_OUT). Closes the
window through Hyprland's Lua dispatcher. `chrome` runs google-chrome-stable
with a separate profile, natively on Wayland, for comparison.

The page announces its phases in the title: idle (8 s), scroll (S seconds,
default 10, bouncing scrollBy every animation frame) and idle again.

Measures, for every process the launch creates (its process tree), plus
Hyprland and Xwayland separately:
  - CPU per process and per thread (idle, scroll, idle again)
  - GPU time per DRM client (drm-engine-* in fdinfo) and VRAM/GTT
  - memory: PSS where readable, else RSS anon+shmem (sandboxed processes
    are not dumpable, so their smaps are unreadable; same for both browsers)
"""
import collections, json, os, re, signal, socket, subprocess, sys, time

BENCH = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(BENCH)
S = os.environ.get("PROBE_OUT") or os.path.join(BENCH, "out")
PORT = 8765
HZ = os.sysconf("SC_CLK_TCK")
PAGE = os.sysconf("SC_PAGE_SIZE")


def args():
    a = sys.argv[1:]
    opts = {"name": a[0], "app": a[1], "fullscreen": False, "scroll": 10, "tabs": 1,
            "urls": [], "env": {}, "keep": False}
    i = 2
    while i < len(a):
        k = a[i]
        if k == "--fullscreen": opts["fullscreen"] = True
        elif k == "--keep": opts["keep"] = True
        elif k == "--scroll": opts["scroll"] = int(a[i + 1]); i += 1
        elif k == "--tabs": opts["tabs"] = int(a[i + 1]); i += 1
        elif k == "--url": opts["urls"].append(a[i + 1]); i += 1
        elif k == "--env": kk, vv = a[i + 1].split("=", 1); opts["env"][kk] = vv; i += 1
        else: sys.exit(f"unknown option {k}")
        i += 1
    return opts


def read(path):
    try:
        with open(path, "rb") as f:
            return f.read().decode(errors="replace")
    except OSError:
        return None


def ppid_map():
    m = {}
    for p in os.listdir("/proc"):
        if not p.isdigit(): continue
        st = read(f"/proc/{p}/stat")
        if not st: continue
        rest = st[st.rindex(")") + 2:].split()
        m[int(p)] = int(rest[1])
    return m


def tree(root):
    m = ppid_map()
    kids = collections.defaultdict(list)
    for p, pp in m.items(): kids[pp].append(p)
    out, stack = [], [root]
    while stack:
        p = stack.pop()
        if p in m:
            out.append(p)
            stack.extend(kids[p])
    return out


def by_comm(name):
    return [int(p) for p in os.listdir("/proc") if p.isdigit() and (read(f"/proc/{p}/comm") or "").strip() == name]


def threads(pid):
    out = {}
    try:
        tids = os.listdir(f"/proc/{pid}/task")
    except OSError:
        return out
    for t in tids:
        st = read(f"/proc/{pid}/task/{t}/stat")
        if not st: continue
        comm = st[st.index("(") + 1:st.rindex(")")]
        rest = st[st.rindex(")") + 2:].split()
        out[int(t)] = (comm, int(rest[11]) + int(rest[12]))
    return out


def proc_type(pid, thread_names):
    # Chrome rewrites its command line as one space-separated string.
    cmd = (read(f"/proc/{pid}/cmdline") or "").replace("\0", " ").split()
    t = next((c.split("=", 1)[1] for c in cmd if c.startswith("--type=")), "main")
    if t == "utility":
        sub = next((c.split("=", 1)[1] for c in cmd if c.startswith("--utility-sub-type=")), "")
        t = "utility:" + sub.split(".")[0] if sub else t
    if "CrGpuMain" in thread_names or "VizCompositorTh" in thread_names and t != "main":
        t = "gpu" if t in ("gpu-process", "main", "zygote") else t
    if t == "gpu-process": t = "gpu"
    if t in ("zygote", "renderer") and "Compositor" in thread_names: t = "renderer"
    if t == "main" and "crashpad" in (read(f"/proc/{pid}/comm") or ""): t = "crashpad"
    return t


def drm_clients(pids):
    """client-id -> (pid, {key: int}) from DRM fdinfo."""
    out = {}
    for pid in pids:
        try:
            fds = os.listdir(f"/proc/{pid}/fdinfo")
        except OSError:
            continue
        for fd in fds:
            info = read(f"/proc/{pid}/fdinfo/{fd}")
            if not info or "drm-client-id" not in info: continue
            vals = {}
            for line in info.splitlines():
                m = re.match(r"(drm-[\w-]+|amd-[\w-]+):\s+(\d+)\s*(KiB|MiB|GiB|ns)?", line)
                if m:
                    scale = {"KiB": 1, "MiB": 1024, "GiB": 1024 * 1024}.get(m.group(3), 1)
                    # Memory in KiB; anything else as reported.
                    vals[m.group(1)] = int(m.group(2)) * scale if m.group(3) != "ns" else int(m.group(2))
            cid = vals.get("drm-client-id")
            if cid is not None and cid not in out:
                out[cid] = (pid, vals)
    return out


def memory(pid):
    """(pss_kib or None, rss_anon_kib, rss_shmem_kib, rss_file_kib)"""
    pss = None
    roll = read(f"/proc/{pid}/smaps_rollup")
    if roll:
        m = re.search(r"^Pss:\s+(\d+)", roll, re.M)
        pss = int(m.group(1)) if m else None
    st = read(f"/proc/{pid}/status") or ""
    g = lambda k: int((re.search(rf"^{k}:\s+(\d+)", st, re.M) or [0, 0])[1])
    return pss, g("RssAnon"), g("RssShmem"), g("RssFile")


class Snapshot:
    def __init__(self, root, extra):
        self.t = time.monotonic()
        self.pids = tree(root)
        self.threads = {p: threads(p) for p in self.pids}
        self.types = {p: proc_type(p, {c for c, _ in self.threads[p].values()}) for p in self.pids}
        self.extra = {name: {p: threads(p) for p in pids} for name, pids in extra.items()}
        self.drm = drm_clients(self.pids)
        self.drm_extra = {name: drm_clients(pids) for name, pids in extra.items()}


def cpu_report(a, b):
    dt = b.t - a.t
    pct = lambda ticks: ticks * 100.0 / HZ / dt
    per_type = collections.Counter()
    per_thread = collections.Counter()
    for p in b.pids:
        for tid, (comm, ticks) in b.threads[p].items():
            before = a.threads.get(p, {}).get(tid, (comm, 0))[1]
            d = ticks - before
            per_type[b.types[p]] += d
            per_thread[(b.types[p], comm)] += d
    extra = {}
    for name in b.extra:
        d = 0
        for p, ths in b.extra[name].items():
            for tid, (_, ticks) in ths.items():
                d += ticks - a.extra[name].get(p, {}).get(tid, ("", 0))[1]
        extra[name] = pct(d)

    def gpu(da, db, types=None):
        busy = collections.Counter()
        for cid, (pid, vals) in db.items():
            before = da.get(cid, (pid, {}))[1]
            for k, v in vals.items():
                if k.startswith("drm-engine-") and not k.startswith("drm-engine-capacity"):
                    key = k[11:] if types is None else f"{types.get(pid, '?')}:{k[11:]}"
                    busy[key] += v - before.get(k, 0)
        return {k: v / 1e9 / dt * 100 for k, v in busy.items() if v > 0}

    return {
        "total": pct(sum(per_type.values())),
        "types": {k: pct(v) for k, v in per_type.most_common()},
        "threads": [(t, c, pct(v)) for (t, c), v in per_thread.most_common(12) if v > 0],
        "extra": extra,
        "gpu": gpu(a.drm, b.drm, b.types),
        "gpu_extra": {name: gpu(a.drm_extra[name], b.drm_extra[name]) for name in b.drm_extra},
    }


def mem_report(snap):
    per_type = collections.defaultdict(lambda: [0, 0, 0, 0, 0])
    for p in snap.pids:
        pss, anon, shmem, file = memory(p)
        e = per_type[snap.types[p]]
        e[0] += 1
        e[1] += pss or 0
        e[2] += 0 if pss is not None else 1
        e[3] += anon + shmem
        e[4] += file
    # Resident GPU memory per process type; "shared" buffers (exported or
    # imported, e.g. frame buffers passed between processes) show up in
    # every process that holds them, so they're summed separately.
    gpu = collections.defaultdict(lambda: [0, 0, 0, 0])  # vram, gtt, shared vram, shared gtt
    for pid, v in snap.drm.values():
        g = gpu[snap.types.get(pid, "?")]
        g[0] += v.get("drm-resident-vram", 0); g[1] += v.get("drm-resident-gtt", 0)
        g[2] += v.get("drm-shared-vram", 0); g[3] += v.get("drm-shared-gtt", 0)
    vram = sum(g[0] for g in gpu.values()); gtt = sum(g[1] for g in gpu.values())
    shared = sum(g[2] + g[3] for g in gpu.values())
    return {"types": dict(per_type), "anon_shmem": sum(e[3] for e in per_type.values()),
            "file": sum(e[4] for e in per_type.values()), "vram": vram, "gtt": gtt,
            "gpu_shared": shared, "gpu": dict(gpu), "procs": len(snap.pids)}


def hypr(cmd):
    return json.loads(subprocess.run(["hyprctl", *cmd, "-j"], capture_output=True, text=True).stdout or "null")


def window(pid):
    for c in hypr(["clients"]) or []:
        if c["pid"] == pid: return c
    return None


def wait_title(pid, pattern, timeout):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        w = window(pid)
        if w and re.search(pattern, w["title"]): return w["title"]
        time.sleep(0.1)
    w = window(pid)
    raise SystemExit(f"timed out waiting for {pattern!r}; title={w and w['title']!r}")


def mem_available():
    return int(re.search(r"MemAvailable:\s+(\d+)", read("/proc/meminfo")).group(1))


def serve():
    """Serves this directory, unless something already listens on PORT."""
    with socket.socket() as s:
        if s.connect_ex(("127.0.0.1", PORT)) == 0:
            return None
    server = subprocess.Popen(
        [sys.executable, "-I", "-m", "http.server", str(PORT), "--bind", "127.0.0.1", "--directory", BENCH],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(0.5)
    return server


def main():
    o = args()
    os.makedirs(S, exist_ok=True)
    server = serve()
    try:
        run(o)
    finally:
        if server:
            server.terminate()


def run(o):
    url = f"http://127.0.0.1:{PORT}/probe.html?scroll={o['scroll']}"
    urls = o["urls"] or [url]
    # Extra tabs (background) load a static copy of the page.
    urls = urls + [f"http://127.0.0.1:{PORT}/probe.html?static&tab={i}" for i in range(1, o["tabs"])]
    env = dict(os.environ, **o["env"])
    log = open(f"{S}/probe-{o['name']}.log", "w")
    avail0 = mem_available()
    if o["app"] == "ours":
        cmd = [f"{REPO}/run.sh"] + (["--start-fullscreen"] if o["fullscreen"] else []) + urls
    else:
        cmd = ["google-chrome-stable", f"--user-data-dir={S}/chrome-profile", "--no-first-run",
               "--no-default-browser-check", "--ozone-platform=wayland"]
        cmd += ["--start-fullscreen"] if o["fullscreen"] else []
        cmd += [f"--app={urls[0]}"] if len(urls) == 1 else urls
    proc = subprocess.Popen(cmd, stdout=log, stderr=log, env=env, start_new_session=True, cwd=REPO)
    root = proc.pid
    extra = {"Hyprland": by_comm("Hyprland"), "Xwayland": by_comm("Xwayland")}
    out = {"name": o["name"]}
    try:
        wait_title(root, r"phase:idle|static page", 40)
        if o["urls"]:
            time.sleep(6)
        else:
            time.sleep(1.5)
        a = Snapshot(root, extra); time.sleep(5); b = Snapshot(root, extra)
        out["idle"] = cpu_report(a, b)
        out["mem_idle"] = mem_report(b)
        out["avail_drop_idle"] = avail0 - mem_available()
        w = window(root)
        out["size"] = w and w["size"]
        if not o["urls"]:
            wait_title(root, r"phase:scroll", 20)
            time.sleep(1.5)
            a = Snapshot(root, extra); time.sleep(min(6, o["scroll"] - 2.5)); b = Snapshot(root, extra)
            out["scroll"] = cpu_report(a, b)
            out["mem_scroll"] = mem_report(b)
            title = wait_title(root, r"phase:idle2", o["scroll"] + 20)
            out["result"] = re.search(r"scroll\[[^\]]*\]", title).group(0)
            time.sleep(1)
            a = Snapshot(root, extra); time.sleep(4); b = Snapshot(root, extra)
            out["idle2"] = cpu_report(a, b)
            out["mem_idle2"] = mem_report(b)
    finally:
        if not o["keep"]:
            w = window(root)
            if w:
                subprocess.run(["hyprctl", "dispatch", f'hl.dsp.window.close({{ window = "address:{w["address"]}" }})'],
                               capture_output=True)
            end = time.monotonic() + 6
            while time.monotonic() < end and proc.poll() is None: time.sleep(0.1)
            out["exit"] = proc.poll()
            for p in tree(root) if proc.poll() is None else []:
                try: os.kill(p, signal.SIGKILL)
                except OSError: pass
            time.sleep(0.5)
            leftovers = [p for p in tree(root)]
            out["leftover"] = len(leftovers)
    json.dump(out, open(f"{S}/probe-{o['name']}.json", "w"), indent=1, default=list)
    print_report(out)


def print_report(out):
    print(f"=== {out['name']}  window={out.get('size')}  {out.get('result', '')}  exit={out.get('exit')} leftover={out.get('leftover')}")
    for phase in ("idle", "scroll", "idle2"):
        r = out.get(phase)
        if not r: continue
        types = " ".join(f"{k}={v:.1f}" for k, v in r["types"].items() if v >= 0.05)
        ex = " ".join(f"{k}={v:.1f}" for k, v in r["extra"].items())
        gpu = " ".join(f"{k}={v:.1f}" for k, v in r["gpu"].items())
        gex = " ".join(f"{n}:{k}={v:.1f}" for n, g in r["gpu_extra"].items() for k, v in g.items())
        print(f"  {phase:6} cpu={r['total']:5.1f}%  [{types}]  +{ex}")
        print(f"         gpu% [{gpu}]  +{gex}")
        if phase == "scroll":
            print("         top threads: " + ", ".join(f"{t}/{c}={v:.1f}" for t, c, v in r["threads"]))
    for key in ("mem_idle", "mem_scroll", "mem_idle2"):
        m = out.get(key)
        if not m: continue
        types = " ".join(f"{k}:{e[0]}p={e[3]/1024:.0f}M" for k, e in sorted(m["types"].items(), key=lambda kv: -kv[1][3]))
        print(f"  {key:10} procs={m['procs']} anon+shmem={m['anon_shmem']/1024:.0f}M file={m['file']/1024:.0f}M  [{types}]")
        gpu = " ".join(f"{k}:vram={g[0]/1024:.0f}M,gtt={g[1]/1024:.0f}M(shared {(g[2]+g[3])/1024:.0f}M)" for k, g in m.get("gpu", {}).items())
        print(f"  {'':10} gpu mem: vram={m['vram']/1024:.0f}M gtt={m['gtt']/1024:.0f}M of which shared={m.get('gpu_shared', 0)/1024:.0f}M  [{gpu}]")
    if "avail_drop_idle" in out:
        print(f"  MemAvailable drop at idle: {out['avail_drop_idle']/1024:.0f}M (noisy: whole system)")


if __name__ == "__main__":
    if sys.argv[1] == "--report":
        print_report(json.load(open(sys.argv[2])))
    else:
        main()
