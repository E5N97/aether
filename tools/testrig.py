"""Tests with a real host, a real GPU and a stand-in device on one Windows PC.

    python tools/testrig.py benchmark              # about 80 s: a fixed moving picture, five times
    python tools/testrig.py benchmark --save       # and keep the result, to compare later ones with
    python tools/testrig.py endurance --hours 8    # sessions one after another, some on bad Wi-Fi

Both start a host of their own (own port, own settings and pairing, only for this PC), so an
installed Aether and its paired devices are not touched. Build it first:
cargo build --release -p aether-host

They measure the host: from capturing a picture to having all of it at the device. Decoding and showing
it add about 6 to 13 ms on an iPad or iPhone, so 12 ms here is what under 25 ms from screen to screen
needs. The whole way is in the logs of real sessions (aether-host sessions).

Leave the PC alone meanwhile. The moving picture fills the main screen, and both tests stop as soon as
somebody uses the mouse or keyboard, here or through Aether.
"""
import argparse, collections, csv, ctypes, hashlib, json, os, platform, random, re, shutil, statistics, subprocess, sys, tempfile, time
from ctypes import wintypes as w

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RESULTS = os.path.join(ROOT, "tools", "benchmark-results.csv")
PORT = 9797

# What every version has to reach on any supported PC, for a 1440p picture or smaller.
MARKS = {"p50": 12.0, "p95": 18.0, "p99": 25.0, "dropped": 0, "sound_lost": 0, "sound_late": 30.0}
# How much worse than the saved result of the same PC still counts as the same.
SLACK = {"p50": (1.10, 0.3), "p95": (1.15, 0.6), "p99": (1.25, 1.5)}

SCENE = """<!doctype html><title>Aether test picture</title><style>html,body{margin:0;background:#111;overflow:hidden;cursor:none}</style>
<canvas id=c></canvas><script>
// The same at every moment of every run: text that scrolls, blocks that cross the screen, and a moving gradient.
const c=document.getElementById('c'),x=c.getContext('2d',{alpha:false}),W=c.width=innerWidth,H=c.height=innerHeight;
const line=i=>Array.from({length:14},(_,k)=>((i*7919+k*104729)%99991).toString(36)).join(' ');
const t0=performance.now();
function draw(t){t=(t-t0)/1000;const g=x.createLinearGradient(0,0,W,H);
for(let i=0;i<6;i++)g.addColorStop(i/5,`hsl(${(i*60+t*40)%360} 45% 22%)`);x.fillStyle=g;x.fillRect(0,0,W,H);
x.font='16px Consolas';x.fillStyle='#ddd';const s=t*300,f=Math.floor(s/22);for(let i=0;i<H/22+1;i++)x.fillText(line(f+i),40,i*22-s%22+16);
for(let i=0;i<8;i++){x.fillStyle=`hsl(${i*45} 80% 60%)`;x.fillRect(((t*(300+i*90)+i*200)%(W+160))-160,H*(i+.5)/8,160,60)}
requestAnimationFrame(draw)}requestAnimationFrame(draw)</script>"""


def idle_seconds():
    class Last(ctypes.Structure):
        _fields_ = [("size", w.UINT), ("time", w.DWORD)]
    last = Last(8, 0)
    ctypes.windll.user32.GetLastInputInfo(ctypes.byref(last))
    ctypes.windll.kernel32.GetTickCount.restype = w.DWORD
    return ((ctypes.windll.kernel32.GetTickCount() - last.time) & 0xFFFFFFFF) / 1000


def die_together():
    """Closing the window or ending this script also ends the host and the picture it has started."""
    class Limits(ctypes.Structure):  # JOBOBJECT_EXTENDED_LIMIT_INFORMATION
        _fields_ = [("times", ctypes.c_int64 * 2), ("flags", w.DWORD), ("sizes", ctypes.c_size_t * 2), ("count", w.DWORD), ("affinity", ctypes.c_size_t),
                    ("priority", w.DWORD * 2), ("io", ctypes.c_uint64 * 6), ("memory", ctypes.c_size_t * 4)]
    k = ctypes.windll.kernel32
    k.CreateJobObjectW.restype = k.GetCurrentProcess.restype = w.HANDLE
    k.SetInformationJobObject.argtypes = [w.HANDLE, ctypes.c_int, ctypes.c_void_p, w.DWORD]
    k.AssignProcessToJobObject.argtypes = [w.HANDLE, w.HANDLE]
    job, limits = k.CreateJobObjectW(None, None), Limits(flags=0x2000)  # KILL_ON_JOB_CLOSE
    if not (k.SetInformationJobObject(job, 9, ctypes.byref(limits), ctypes.sizeof(limits)) and k.AssignProcessToJobObject(job, k.GetCurrentProcess())):
        print("note: if this is interrupted, close the moving picture and aether-host.exe by hand")


def footprint(process):
    """Private memory in MB, handles, and GDI and USER objects of a running program."""
    class Memory(ctypes.Structure):
        _fields_ = [("cb", w.DWORD), ("faults", w.DWORD)] + [(f"s{i}", ctypes.c_size_t) for i in range(8)] + [("private", ctypes.c_size_t)]
    h = w.HANDLE(int(process._handle))
    m, n = Memory(cb=ctypes.sizeof(Memory)), w.DWORD()
    ctypes.windll.psapi.GetProcessMemoryInfo(h, ctypes.byref(m), m.cb)
    ctypes.windll.kernel32.GetProcessHandleCount(h, ctypes.byref(n))
    objects = sum(ctypes.windll.user32.GetGuiResources(h, i) for i in (0, 1))
    return m.private / 1e6, n.value, objects


def fingerprint(key_file):
    """SHA-256 of the public key, which is at the end of the key file (P-256, PKCS#8)."""
    point = open(key_file, "rb").read()[-65:]
    assert point[0] == 4, "not a key of the kind Aether makes"
    return hashlib.sha256(bytes.fromhex("3059301306072a8648ce3d020106082a8648ce3d030107034200") + point).hexdigest()


class InUse(Exception):
    """Somebody has started to use this PC."""


class Rig:
    """A host with settings and a paired stand-in device in a folder of its own."""

    def __init__(self, exe):
        self.exe, self.dir, self.host, self.picture = exe, tempfile.mkdtemp(prefix="aether-test-"), None, None
        self.key = os.path.join(self.dir, "device.der")
        self.env = dict(os.environ, AETHER_DATA_DIR=self.dir, AETHER_DOWNLOADS=self.dir)
        json.dump({"check_updates": False, "virtual_display": False}, open(os.path.join(self.dir, "config.json"), "w"))

    def __enter__(self):
        self.start_host()
        self.run("probe", f"127.0.0.1:{PORT}", "--identity", self.key)  # makes the device's key
        device = {"fingerprint": fingerprint(self.key), "name": "Test device", "os": "test", "paired_at": 1}
        json.dump({"devices": [device]}, open(os.path.join(self.dir, "paired-devices.json"), "w"))
        return self

    def __exit__(self, *_):
        for p in (self.picture, self.host):
            if p and p.poll() is None:
                p.terminate()
                p.wait(10)
        self.log.close()
        for _ in range(20):
            shutil.rmtree(self.dir, ignore_errors=True)
            if not os.path.exists(self.dir):
                return
            time.sleep(0.25)
        print("could not remove", self.dir)

    def run(self, *args, timeout=60):
        return subprocess.run([self.exe, *args], env=self.env, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=timeout)

    def start_host(self):
        if self.host:
            self.log.close()
        self.log = open(os.path.join(self.dir, "output.txt"), "ab")
        self.host = subprocess.Popen([self.exe, "serve", "--bind", f"127.0.0.1:{PORT}"], env=self.env, stdout=self.log, stderr=self.log,
                                     creationflags=subprocess.CREATE_NO_WINDOW)
        for _ in range(40):
            if "online" in self.run("probe", f"127.0.0.1:{PORT}", "--identity", self.key).stdout:
                return
            if self.host.poll() is not None:
                break
            time.sleep(0.25)
        raise SystemExit("the test host did not start:\n" + self.output()[-2000:])

    def output(self):
        return open(os.path.join(self.dir, "output.txt"), encoding="utf-8", errors="replace").read()

    def show_picture(self):
        page = os.path.join(self.dir, "picture.html")
        open(page, "w", encoding="utf-8").write(SCENE)
        edge = next(p for p in (os.path.join(os.environ[v], r"Microsoft\Edge\Application\msedge.exe") for v in ("ProgramFiles(x86)", "ProgramFiles")) if os.path.exists(p))
        self.picture = subprocess.Popen([edge, "--app=file:///" + page.replace("\\", "/"), "--start-fullscreen", "--window-position=0,0", "--no-first-run",
                                         "--disable-extensions", "--disable-sync", "--user-data-dir=" + os.path.join(self.dir, "edge")],
                                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(4)

    def session(self, seconds, *more, vanish=False):
        """One session: the figures the device reports, or None and what went wrong. `vanish`: the
        device is gone after that time without a goodbye, as a phone that runs flat."""
        p = subprocess.Popen([self.exe, "recv", f"127.0.0.1:{PORT}", "--identity", self.key, "-q", "-s", str(seconds + 60 * vanish), *more], env=self.env,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding="utf-8", errors="replace")
        start, stop = time.time(), None
        while stop is None:
            try:
                out, err = p.communicate(timeout=0.5)
                break
            except subprocess.TimeoutExpired:
                t = time.time() - start
                if idle_seconds() < t - 5:  # at the start, the host itself moves the mouse to wake the screen
                    stop = "in use"
                elif vanish and t >= seconds:
                    stop = ""
                elif t > seconds + 60:
                    stop = "did not end"
        if stop is not None:
            p.kill()
            p.communicate()
            if stop == "in use":
                raise InUse
            return None, stop
        if vanish:
            return None, "ended by itself: " + err.strip()[-300:]
        m = re.search(r"^RESULT (.*)$", out, re.M)
        return ({k: float(v) for k, v in (x.split("=") for x in m[1].split())}, "") if m else (None, (err or out).strip()[-400:])


def version(exe):
    return subprocess.run([exe, "--version"], capture_output=True, text=True).stdout.split()[-1]


def gpu(rig):
    d = rig.run("displays").stdout.splitlines()
    m = re.search(r"\] (\S+ @ \d+ Hz).* on (.+?)\s+at", d[0]) if d else None
    return (m[1].replace("×", "x"), m[2]) if m else ("?", "?")


def wait_idle(seconds):
    if idle_seconds() < seconds:
        print(f"waiting until nobody has used this PC for {seconds} s", flush=True)
        while idle_seconds() < seconds:
            time.sleep(2)


def benchmark(a):
    wait_idle(a.wait_idle)
    with Rig(a.host) as rig:
        mode, card = gpu(rig)
        rig.show_picture()
        rig.session(4)  # the first one also starts the encoder's driver
        runs = []
        for i in range(a.runs):
            r, why = rig.session(a.seconds)
            if not r:
                raise SystemExit("the session failed: " + why)
            runs.append(r)
            print(f"run {i + 1}: {r['fps']:6.1f} fps  typical {r['p50']:5.2f} ms  95% under {r['p95']:5.2f}  99% under {r['p99']:5.2f}  dropped {r['dropped']:.0f}  sound up to {r['sound_late']:.1f} ms late")
    now = {k: round(statistics.median(r[k] for r in runs), 2) for k in ("fps", "mbps", "p50", "p95", "p99")}
    now |= {k: int(sum(r[k] for r in runs)) for k in ("dropped", "sound_lost")} | {"sound_late": max(r["sound_late"] for r in runs)}
    now = {"date": time.strftime("%Y-%m-%d"), "version": version(a.host), "pc": f"{card}, {platform.system()} {platform.release()}", "mode": mode, **now}
    before = [r for r in csv.DictReader(open(RESULTS, encoding="utf-8"))] if os.path.exists(RESULTS) else []
    before = [r for r in before if (r["pc"], r["mode"]) == (now["pc"], now["mode"])]
    bad = [f"{k} is {now[k]}, and has to be {m} or less" for k, m in MARKS.items() if now[k] > m]
    if before:
        old = before[-1]
        print(f"before ({old['version']}, {old['date']}): typical {old['p50']} ms  95% under {old['p95']}  99% under {old['p99']}")
        bad += [f"{k} was {old[k]} in {old['version']} and is {now[k]}" for k, (times, plus) in SLACK.items() if now[k] > float(old[k]) * times + plus]
        if now["fps"] < float(old["fps"]) * 0.97:
            bad.append(f"fps was {old['fps']} in {old['version']} and is {now['fps']}")
    print(f"{now['version']} on {now['pc']}, {mode}: {now['fps']} fps  typical {now['p50']} ms  95% under {now['p95']}  99% under {now['p99']}  dropped {now['dropped']}")
    if a.save and not bad:
        new = not os.path.exists(RESULTS)
        with open(RESULTS, "a", newline="", encoding="utf-8") as f:
            out = csv.DictWriter(f, now.keys())
            if new:
                out.writeheader()
            out.writerow(now)
    print("PASS" if not bad else "FAIL\n  " + "\n  ".join(bad))
    return not bad


# Kinds of session: name, how often, extra arguments, and the share of pictures that may be lost.
LINKS = [("clean", 5, [], 0.0005), ("2% loss", 2, ["--loss", "2", "--burst", "3"], 0.02), ("5% loss in bursts", 1, ["--loss", "5", "--burst", "6"], 0.10)]


def endurance(a):
    wait_idle(a.wait_idle)
    began = time.time()
    end, n, bad, first, last = time.time() + a.hours * 3600, 0, [], None, None
    kinds, lost = collections.Counter(), 0
    rng = random.Random(a.seed)
    # Keeps the PC awake, not its screen setting: this process only, and until it ends.
    ctypes.windll.kernel32.SetThreadExecutionState(0x80000000 | 0x1 | 0x2)
    with Rig(a.host) as rig:
        rig.show_picture()
        while time.time() < end:
            n += 1
            name, _, more, may_lose = rng.choices(LINKS, [k[1] for k in LINKS])[0]
            seconds = min(rng.randint(a.shortest, a.longest), max(5, int(end - time.time())))
            how = rng.choices(["ends", "vanishes"], [3, 1])[0]
            at = time.strftime("%H:%M:%S")
            try:
                r, why = rig.session(seconds, *more, vanish=how == "vanishes")
            except InUse:
                print(f"{at} stopped: somebody is using this PC")
                n -= 1
                break
            if why:
                bad.append(f"{at} session {n} ({name}) failed: {why}")
            elif r:
                if r["dropped"] > r["fps"] * seconds * may_lose:
                    bad.append(f"{at} session {n} ({name}) lost {r['dropped']:.0f} of {r['fps'] * seconds:.0f} pictures")
                if r["fps"] < 20:
                    bad.append(f"{at} session {n} ({name}): only {r['fps']} fps")
                if r["sound_late"] > 100:
                    bad.append(f"{at} session {n} ({name}): sound came {r['sound_late']:.0f} ms late")
            kinds[f"{name}, {how}"] += 1
            if rig.host.poll() is not None:
                bad.append(f"{at} the host stopped (exit code {rig.host.returncode}) after session {n}")
                print(rig.output()[-3000:])
                rig.start_host()
                first = None
                lost += 1
            for _ in range(60):  # until the host has let go of the session, also of one that vanished
                if rig.output().count("aether-recv disconnected: ") + rig.output().count("session ended: ") >= n - lost:
                    break
                time.sleep(0.5)
            else:
                lost += 1
                bad.append(f"{at} the host still held session {n} ({name}, {how}) 30 s after it was over")
            time.sleep(2)
            last = footprint(rig.host)
            if n == 3:
                first = last  # everything that is loaded once is there by now
            print(f"{at} {n:4} {seconds:5} s {name:18} {how:8} " + (f"{r['fps']:5.0f} fps {r['p50']:6.2f} ms, 99% under {r['p99']:6.2f}, lost {r['dropped']:.0f}, sound {r['sound_late']:3.0f} ms late" if r else why or "-") +
                  f" | {last[0]:.0f} MB, {last[1]} handles, {last[2]} windows and pictures", flush=True)
    if first and n > 6:
        for what, was, now, more in zip(("memory (MB)", "handles", "windows and pictures"), first, last, (30, 60, 20)):
            if now > was + more:
                bad.append(f"{what} grew from {was:.0f} to {now:.0f}")
    print(f"{n} sessions in {(time.time() - began) / 3600:.1f} h: " + ", ".join(f"{v} {k}" for k, v in kinds.most_common()))
    print("PASS" if not bad else "FAIL\n  " + "\n  ".join(bad))
    return not bad


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--host", default=os.path.join(ROOT, "target", "release", "aether-host.exe"), help="the aether-host.exe to test")
    s = p.add_subparsers(dest="what", required=True)
    b = s.add_parser("benchmark")
    b.add_argument("--runs", type=int, default=5)
    b.add_argument("--seconds", type=int, default=12)
    b.add_argument("--save", action="store_true", help="add the result to tools/benchmark-results.csv if it passes")
    e = s.add_parser("endurance")
    for x in (b, e):
        x.add_argument("--wait-idle", type=int, default=20, help="start once nobody has used the PC for this many seconds")
    e.add_argument("--hours", type=float, default=8)
    e.add_argument("--shortest", type=int, default=20, help="seconds")
    e.add_argument("--longest", type=int, default=900, help="seconds")
    e.add_argument("--seed", type=int, default=1)
    a = p.parse_args()
    if not os.path.exists(a.host):
        sys.exit(f"no {a.host}: build it, or name another with --host")
    die_together()
    try:
        sys.exit(0 if {"benchmark": benchmark, "endurance": endurance}[a.what](a) else 1)
    except InUse:
        sys.exit("stopped: somebody is using this PC")
