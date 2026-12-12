#!/usr/bin/env python3
"""Portable benchmark harness for browserbridge v2 work.

Measures one native-messaging host binary (bridge) and one hub binary, with
speed AND memory metrics, so baseline and improved builds compare on equal
footing on the same machine. All hosts run against the same fake-tmux helper.

Bridge metrics:
  startup_pong_ms      spawn -> first pong reply (40 fresh spawns, median/p95)
  ping64_us            steady-state 64B ping/pong round trip (1000 ops)
  ping8k_us            8KB payload ping/pong (500 ops)
  save_1MB_ms / save_10MB_ms   save frame round trips (10 ops)
  run_echo_ms          full 'echo hi' tmux run -> result (50 runs, median/p95)
  run_seq100k_ms       'seq 1 100000' ~588KB output (15 runs)
  run_cat_secrets_ms   'cat' 20k secret lines: redaction throughput (15 runs)
  max_rss_kb           VmHWM after the heavy loop
  cpu_ms               host utime+stime accumulated over the whole suite

Hub metrics (hub_bench):
  route_msgs_per_sec   client->agent->hub->client routed messages
  login_ms             fresh WS connect+login round trip
  hub_max_rss_kb       hub VmHWM after the route loop

Writes JSON to the path in argv[3].
Usage: bench2.py <host-bin> <hub-bin> <out.json> [--no-hub]
"""
import json, os, shutil, socket, statistics, struct, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
FAKE = os.path.join(HERE, "fake-tmux")
CLK = os.sysconf("SC_CLK_TCK")


def rss_kb(pid):
    try:
        with open(f"/proc/{pid}/status") as f:
            for line in f:
                if line.startswith("VmHWM:"):
                    return int(line.split()[1])
    except OSError:
        return 0
    return 0


def cpu_ms(pid):
    try:
        with open(f"/proc/{pid}/stat") as f:
            parts = f.read().split()
        utime, stime = int(parts[13]), int(parts[14])
        return (utime + stime) * 1000.0 / CLK
    except (OSError, IndexError, ValueError):
        return 0.0


class HostProc:
    def __init__(self, cmd, tag):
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
        env.pop("BB_POLL_MS", None)
        env.pop("BB_ENSURE_REVERIFY", None)
        self.session = f"bench_{tag}"
        self.tempdir = self.temp
        self.cpu_start = 0.0
        self.p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.DEVNULL, env=env)
        self.buf = b""

    def send(self, obj):
        raw = json.dumps(obj).encode()
        self.p.stdin.write(struct.pack("<I", len(raw)) + raw)
        self.p.stdin.flush()

    def recv(self, timeout=30.0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            while True:
                idx = self.buf.find(b"\x00")
                # frames are length-prefixed, so scan by header instead
                break
            if len(self.buf) >= 4:
                (n,) = struct.unpack("<I", self.buf[:4])
                if len(self.buf) >= 4 + n:
                    payload = self.buf[4:4 + n]
                    self.buf = self.buf[4 + n:]
                    return json.loads(payload)
            os.set_blocking(self.p.stdout.fileno(), False)
            try:
                chunk = self.p.stdout.read(65536)
            except (BlockingIOError, InterruptedError):
                chunk = None
            os.set_blocking(self.p.stdout.fileno(), True)
            if chunk:
                self.buf += chunk
            elif self.p.poll() is not None:
                raise RuntimeError("host exited")
            else:
                time.sleep(0.001)
        raise TimeoutError("no reply")

    def ping(self, size, tag="p"):
        body = "x" * size
        self.send({"type": "ping", "id": tag, "pad": body})
        return self.recv()

    def run(self, body, timeout=120):
        self.send({"type": "run", "id": f"r{time.time_ns()}", "mode": "lines",
                   "body": body, "timeout": timeout})
        return self.recv()

    def save(self, path, content, n):
        self.send({"type": "save", "id": f"s{n}", "site": "qwen", "path": path,
                   "content": content})
        return self.recv()

    def close(self):
        try:
            self.p.stdin.close()
            self.p.wait(timeout=10)
        except Exception:
            self.p.kill()


def bench_host(host_bin, tag):
    m = {}
    # 1. startup -> first pong (fresh spawns)
    lat = []
    for i in range(40):
        h = HostProc([host_bin], tag)
        t0 = time.perf_counter()
        h.ping(0, "p0")
        lat.append((time.perf_counter() - t0) * 1000)
        h.send({"type": "ping", "id": "bye"})
        h.recv()
        h.close()
        shutil.rmtree(h.tempdir, ignore_errors=True)
    m["startup_pong_ms_median"] = round(statistics.median(lat), 3)
    m["startup_pong_ms_p95"] = round(sorted(lat)[int(0.95 * len(lat)) - 1], 3)

    h = HostProc([host_bin], tag)
    h.cpu_start = cpu_ms(h.p.pid)

    # 2. steady-state pings
    h.ping(0, "warm")
    lat = []
    for i in range(1000):
        t0 = time.perf_counter()
        h.ping(64, f"p{i}")
        lat.append((time.perf_counter() - t0) * 1e6)
    m["ping64_us_median"] = round(statistics.median(lat), 1)
    lat = []
    for i in range(500):
        t0 = time.perf_counter()
        h.ping(8192, f"q{i}")
        lat.append((time.perf_counter() - t0) * 1e6)
    m["ping8k_us_median"] = round(statistics.median(lat), 1)

    # 3. saves
    blob = os.urandom(1024 * 1024).hex()  # 2 MiB text
    for size_mb, key in ((1, "save_1MB_ms"), (10, "save_10MB_ms")):
        content = blob[: size_mb * 1024 * 1024 // 2]
        lat = []
        for i in range(10):
            t0 = time.perf_counter()
            r = h.save(f"{size_mb}mb.txt", content, i)
            dt = (time.perf_counter() - t0) * 1000
            if r.get("type") != "saved":
                raise RuntimeError(f"save failed: {r}")
            lat.append(dt)
        m[key] = round(statistics.median(lat), 2)

    # 4. runs
    lat = []
    for i in range(50):
        t0 = time.perf_counter()
        r = h.run("echo hi")
        dt = (time.perf_counter() - t0) * 1000
        if r.get("type") != "result" or r.get("status") != "done":
            raise RuntimeError(f"echo run failed: {r}")
        lat.append(dt)
    m["run_echo_ms_median"] = round(statistics.median(lat), 3)
    m["run_echo_ms_p95"] = round(sorted(lat)[int(0.95 * len(lat)) - 1], 3)

    lat = []
    for i in range(15):
        t0 = time.perf_counter()
        r = h.run("seq 1 100000")
        dt = (time.perf_counter() - t0) * 1000
        if r.get("status") != "done":
            raise RuntimeError(f"seq failed: {r.get('status')}")
        lat.append(dt)
    m["run_seq100k_ms_median"] = round(statistics.median(lat), 1)

    secret_lines = "\n".join(
        f"line{i} password=secret{i} token=tok{i} authorization: Bearer b{i}"
        for i in range(20000)
    )
    sp = os.path.join(h.tempdir, "secrets.txt")
    with open(sp, "w") as f:
        f.write(secret_lines)
    lat = []
    for i in range(15):
        t0 = time.perf_counter()
        r = h.run(f"cat {sp}")
        dt = (time.perf_counter() - t0) * 1000
        if r.get("status") != "done" or "[REDACTED]" not in r.get("output", ""):
            raise RuntimeError(f"secrets run failed: {r.get('status')}")
        lat.append(dt)
    m["run_cat_secrets_ms_median"] = round(statistics.median(lat), 1)

    m["max_rss_kb"] = rss_kb(h.p.pid)
    m["cpu_ms"] = round(cpu_ms(h.p.pid) - h.cpu_start, 1)
    m["size_bytes"] = os.path.getsize(host_bin)
    h.close()
    shutil.rmtree(h.tempdir, ignore_errors=True)
    return m


# ---------- hub benchmark ----------

def ws_connect(port, name, token):
    import socket, hashlib, base64
    s = socket.create_connection(("127.0.0.1", port), timeout=10)
    key = base64.b64encode(os.urandom(16)).decode()
    req = (f"GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\n"
           f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
           f"Sec-WebSocket-Version: 13\r\n\r\n")
    s.sendall(req.encode())
    hdr = b""
    while b"\r\n\r\n" not in hdr:
        hdr += s.recv(4096)
    if b"101" not in hdr.split(b"\r\n")[0]:
        raise RuntimeError("handshake failed: " + hdr[:120].decode(errors="replace"))

    def send_text(obj):
        raw = json.dumps(obj).encode()
        mask = os.urandom(4)
        n = len(raw)
        if n < 126:
            hdr = bytes([0x81, 0x80 | n])
        elif n < 65536:
            hdr = bytes([0x81, 0x80 | 126]) + struct.pack(">H", n)
        else:
            hdr = bytes([0x81, 0x80 | 127]) + struct.pack(">Q", n)
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(raw))
        s.sendall(hdr + mask + masked)

    def recv_frame():
        h = s.recv(2)
        if len(h) < 2:
            raise RuntimeError("closed")
        op = h[0] & 0x0F
        ln = h[1] & 0x7F
        if ln == 126:
            ln = struct.unpack(">H", s.recv(2))[0]
        elif ln == 127:
            ln = struct.unpack(">Q", s.recv(8))[0]
        data = b""
        while len(data) < ln:
            data += s.recv(ln - len(data))
        return op, data

    send_text({"kind": "login", "name": name, "token": token})
    deadline = time.time() + 10
    while time.time() < deadline:
        op, data = recv_frame()
        if op == 1:
            msg = json.loads(data)
            if msg.get("kind") == "login-ok":
                return s, send_text, recv_frame
            if msg.get("kind") == "error":
                raise RuntimeError(msg)
    raise TimeoutError("login")


def bench_hub(hub_bin, n_msgs=2000):
    m = {}
    temp = tempfile.mkdtemp(prefix="bb-hubbench-")
    token_file = os.path.join(temp, "token")
    with open(token_file, "w") as f:
        f.write("bench-token-123")
    env = dict(os.environ)
    env.update({"BB_HUB_DIR": os.path.join(temp, "state"), "HOME": temp})
    env.pop("BB_HUB_TOKEN", None)
    # Pick a free port ourselves: older hub binaries announce their configured
    # port (0), not the ephemeral one actually bound.
    free = socket.socket()
    free.bind(("127.0.0.1", 0))
    port = free.getsockname()[1]
    free.close()
    p = subprocess.Popen([hub_bin, "--port", str(port), "--token-file", token_file],
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    deadline = time.time() + 15
    while time.time() < deadline:
        try:
            s = socket.create_connection(("127.0.0.1", port), timeout=1)
            s.close()
            break
        except OSError:
            time.sleep(0.05)
    else:
        raise RuntimeError("hub never started")

    # login latency
    lat = []
    for i in range(20):
        t0 = time.perf_counter()
        s, snd, rcv = ws_connect(port, "cli", "bench-token-123")
        lat.append((time.perf_counter() - t0) * 1000)
        s.close()
    m["login_ms_median"] = round(statistics.median(lat), 2)

    # routed message throughput: agent1 <-> agent2 via hub
    sa, snda, rcva = ws_connect(port, "agent1", "bench-token-123")
    sb, sndb, rcvb = ws_connect(port, "agent2", "bench-token-123")
    rcva = make_nonblocking_reader(rcva)
    rcvb = make_nonblocking_reader(rcvb)
    t0 = time.perf_counter()
    for i in range(n_msgs):
        sndb({"kind": "msg", "to": "agent1", "id": f"m{i}",
              "payload": {"t": "prompt", "text": "x" * 200}})
    got = 0
    deadline = time.time() + 120
    while got < n_msgs and time.time() < deadline:
        msg = rcva()
        if msg and msg.get("kind") == "send":
            got += 1
    dt = time.perf_counter() - t0
    m["route_msgs"] = n_msgs
    m["route_seconds"] = round(dt, 3)
    m["route_msgs_per_sec"] = round(n_msgs / dt, 1)
    m["hub_max_rss_kb"] = rss_kb(p.pid)
    sa.close(); sb.close()
    p.terminate()
    p.wait(timeout=10)
    shutil.rmtree(temp, ignore_errors=True)
    return m


def make_nonblocking_reader(recv_frame):
    # wrap the raw (op, data) frame reader into a JSON message reader
    def read_msg():
        op, data = recv_frame()
        if op == 1:
            return json.loads(data)
        return None
    return read_msg


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    flags = {a for a in sys.argv[1:] if a.startswith("--")}
    host_bin = args[0] if len(args) > 0 else sys.exit("need host bin")
    hub_bin = args[1] if len(args) > 1 else None
    out = args[2] if len(args) > 2 else "bench2_report.json"
    report = {"host": os.path.abspath(host_bin), "generated": time.strftime("%Y-%m-%d %H:%M:%S")}
    print("benching bridge host...", flush=True)
    report["bridge"] = bench_host(host_bin, os.path.basename(host_bin))
    if hub_bin and "--no-hub" not in flags:
        print("benching hub...", flush=True)
        report["hub"] = bench_hub(hub_bin)
    with open(out, "w") as f:
        json.dump(report, f, indent=2)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
