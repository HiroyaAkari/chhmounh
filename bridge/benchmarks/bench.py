#!/usr/bin/env python3
"""Benchmark harness: Python bridge.py vs Rust browserbridge-host.

Both hosts run against the SAME fake-tmux binary and identical polling
cadence (BB_POLL_MS=100) for parity columns; the Rust adaptive column uses
the default 15ms->100ms cadence to show the latency improvement.

Metrics per host:
  startup_pong_ms   spawn -> first pong reply (40 fresh spawns, median/p95)
  ping64_us         steady-state 64B ping/pong round trip (1000 ops)
  ping8k_us         8KB payload ping/pong round trip (500 ops)
  save_100KB/1MB/10MB_ms   full save frame round trip (10 ops, fresh content)
  run_echo_ms       full 'echo hi' tmux run -> result (50 runs, median/p95)
  run_seq100k_ms    'seq 1 100000' (~588KB output): capture+redact+log+frame (15)
  run_cat_secrets_ms 'cat' 20k secret lines: redaction throughput (15)
  max_rss_kb        VmHWM after the 10MB save loop
  cpu_ms            host utime+stime accumulated over the whole suite
  size              binary size in bytes

Writes bench_report.json.
"""
import json, os, shutil, statistics, struct, subprocess, sys, tempfile, time

UPLOAD = "/home/z/my-project/upload/browserbridge-extracted/browserbridge-mvp/bridge"
RUST = "/home/z/my-project/download/browserbridge-rust/bin-prebuilt/browserbridge-host"
FAKE = "/home/z/my-project/download/browserbridge-rust/bin-prebuilt/fake-tmux"
OUT = "/home/z/my-project/scripts/bench_report.json"

CLK = os.sysconf("SC_CLK_TCK")


class HostProc:
    def __init__(self, cmd, tag, poll_ms="100", ensure_reverify=True):
        self.temp = tempfile.mkdtemp(prefix=f"bb-bench-{tag}-")
        bindir = os.path.join(self.temp, "bin")
        os.makedirs(bindir)
        shutil.copy(FAKE, os.path.join(bindir, "tmux"))
        os.chmod(os.path.join(bindir, "tmux"), 0o755)
        env = dict(os.environ)
        env.update({
            "PATH": bindir + os.pathsep + env.get("PATH", ""),
            "BB_FAKE_STATE": os.path.join(self.temp, "state"),
            "BB_SESSION": f"bench_{tag}",
            "BB_LOG_DIR": os.path.join(self.temp, "logs"),
            "HOME": self.temp,
        })
        if poll_ms:
            env["BB_POLL_MS"] = poll_ms
        else:
            env.pop("BB_POLL_MS", None)
        if ensure_reverify:
            env["BB_ENSURE_REVERIFY"] = "1"
        else:
            env.pop("BB_ENSURE_REVERIFY", None)
        self.session = f"bench_{tag}"
        self.tmux_bin = os.path.join(bindir, "tmux")
        self.t0 = time.perf_counter()
        self.p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.DEVNULL, env=env)
        self.buf = b""
        self.fd = self.p.stdout.fileno()

    def reset_session(self):
        """Kill the fake tmux session so the next run starts with an empty
        pane/history (mirrors real tmux's bounded history)."""
        subprocess.run([self.tmux_bin, "kill-session", "-t", self.session],
                       capture_output=True)


    def send(self, obj):
        data = json.dumps(obj).encode()
        self.p.stdin.write(struct.pack("<I", len(data)) + data)
        self.p.stdin.flush()

    def recv(self, timeout=60.0):
        import select
        deadline = time.time() + timeout
        while True:
            while len(self.buf) >= 4:
                (n,) = struct.unpack("<I", self.buf[:4])
                if len(self.buf) < 4 + n:
                    break
                payload, self.buf = self.buf[4:4+n], self.buf[4+n:]
                return json.loads(payload.decode())
            remain = deadline - time.time()
            if remain <= 0:
                return None
            r, _, _ = select.select([self.fd], [], [], min(0.2, remain))
            if r:
                chunk = os.read(self.fd, 1 << 22)
                if not chunk:
                    return None
                self.buf += chunk

    def roundtrip(self, obj):
        t = time.perf_counter()
        self.send(obj)
        self.recv()
        return (time.perf_counter() - t) * 1000.0

    def run_frame(self, rid, body, mode="lines", timeout=120):
        self.send({"id": rid, "type": "run", "mode": mode, "body": body, "timeout": timeout})
        frames = 0
        while True:
            v = self.recv()
            frames += 1
            if v is None or v.get("type") == "result":
                return frames

    def cpu_ms(self):
        try:
            with open(f"/proc/{self.p.pid}/stat") as f:
                parts = f.read().split()
            utime, stime = int(parts[13]), int(parts[14])
            return (utime + stime) * 1000.0 / CLK
        except Exception:
            return None

    def rss_kb(self):
        try:
            with open(f"/proc/{self.p.pid}/status") as f:
                for line in f:
                    if line.startswith("VmHWM:"):
                        return int(line.split()[1])
        except Exception:
            pass
        return None

    def close(self):
        try:
            self.p.stdin.close()
            self.p.wait(timeout=5)
        except Exception:
            self.p.kill()
        self.tempdir = self.temp


def timed_startup(cmd, tag, poll_ms, n=40):
    """Spawn a fresh host and time spawn -> first pong."""
    samples = []
    procs = []
    last = None
    for i in range(n):
        h = HostProc(cmd, f"{tag}-s", poll_ms)
        t = h.roundtrip({"type": "ping", "id": i})
        samples.append(t)
        last = h.rss_kb()  # peak RSS right after startup + 1 ping
        h.close()
    return samples, last


def bench_host(name, cmd, poll_ms, ensure_reverify=True):
    r = {"name": name}
    # 1. startup latency (+ idle RSS after startup)
    s, idle_rss = timed_startup(cmd, name, poll_ms)
    r["startup_pong_median_ms"] = statistics.median(s)
    r["startup_pong_p95_ms"] = sorted(s)[int(0.95 * len(s)) - 1]
    r["startup_rss_kb"] = idle_rss
    # steady host for the rest
    h = HostProc(cmd, name, poll_ms, ensure_reverify=ensure_reverify)
    # warmup
    for i in range(50):
        h.roundtrip({"type": "ping", "id": i})
    # 2. ping/pong
    small = [h.roundtrip({"type": "ping", "id": i}) for i in range(1000)]
    r["ping64_median_us"] = statistics.median(small) * 1000
    r["ping64_ops_per_sec"] = 1000.0 / (statistics.mean(small) / 1000.0)
    big_payload = "x" * 8192
    big = [h.roundtrip({"type": "ping", "id": i, "pad": big_payload}) for i in range(500)]
    r["ping8k_median_us"] = statistics.median(big) * 1000
    # 3. saves (fresh content every time, full write path)
    def bench_save(label, size, n=10):
        lat, mb = [], []
        base = "abcdefgh" * 64  # 512-char base block
        for i in range(n):
            content = (f"line-{i}-" + base * (size // len(base) + 1))[:size]
            assert len(content) == size, (len(content), size)
            t = h.roundtrip({"type": "save", "id": f"sv{i}", "site": "zai",
                             "path": f"f{label}_{i}.txt", "content": content})
            lat.append(t)
            mb.append(size / 1024 / 1024 / (t / 1000.0))
        r[f"save_{label}_median_ms"] = statistics.median(lat)
        r[f"save_{label}_mbs"] = statistics.median(mb)
        return lat
    bench_save("100KB", 100 * 1024)
    bench_save("1MB", 1024 * 1024)
    lat10 = bench_save("10MB", 10 * 1024 * 1024, n=8)
    r["max_rss_kb"] = h.rss_kb()
    # 4. runs through tmux (fresh session each run: bounded pane history)
    h.run_frame("warm", ["echo warmup"])
    echoes = []
    for i in range(50):
        h.reset_session()
        t = time.perf_counter()
        h.run_frame(f"e{i}", ["echo hi"])
        echoes.append((time.perf_counter() - t) * 1000)
    r["run_echo_median_ms"] = statistics.median(echoes)
    r["run_echo_p95_ms"] = sorted(echoes)[int(0.95 * len(echoes)) - 1]
    seqs = []
    for i in range(15):
        h.reset_session()
        t = time.perf_counter()
        h.run_frame(f"q{i}", ["seq 1 100000"])
        seqs.append((time.perf_counter() - t) * 1000)
    r["run_seq100k_median_ms"] = statistics.median(seqs)
    # secrets: 20000 password= lines via cat
    secrets_path = os.path.join(h.temp, "secrets.txt")
    with open(secrets_path, "w") as f:
        f.write("password=abc123 api_key=zzz\n" * 20000)
    secs = []
    for i in range(15):
        h.reset_session()
        t = time.perf_counter()
        h.run_frame(f"c{i}", [f"cat '{secrets_path}'"])
        secs.append((time.perf_counter() - t) * 1000)
    r["run_cat_secrets_median_ms"] = statistics.median(secs)
    r["cpu_total_ms"] = h.cpu_ms()
    h.close()
    return r


def main():
    which = sys.argv[1] if len(sys.argv) > 1 else "all"
    results = []
    if which in ("all", "py"):
        results.append(bench_host("python", ["python3", os.path.join(UPLOAD, "bridge.py")], "100"))
    if which in ("all", "rs"):
        results.append(bench_host("rust-parity", [RUST], "100"))
        results.append(bench_host("rust-tuned", [RUST], None, ensure_reverify=False))
    for res in results:
        # binary sizes
        if res["name"] != "python":
            res["binary_bytes"] = os.path.getsize(RUST)
        else:
            res["binary_bytes"] = os.path.getsize(os.path.join(UPLOAD, "bridge.py"))
    with open(OUT, "w") as f:
        json.dump(results, f, indent=2)
    print(json.dumps(results, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
