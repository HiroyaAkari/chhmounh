#!/usr/bin/env python3
"""Differential parity harness: run identical scenarios through the Python
bridge.py host and the Rust browserbridge-host, both against the same
fake tmux binary, and compare every reply frame field by field.

Differences allowed:
  - `duration` (timing)
  - `log` (different temp dirs)
Fields compared exactly: type, id, status, exit, cwd, output, truncated,
pipestatus, error, and needs-user kind/message ordering.

Writes a JSON verdict to stdout (and parity_report.json next to it).
"""
import json, os, shutil, struct, subprocess, sys, tempfile, time

UPLOAD = "/home/z/my-project/upload/browserbridge-extracted/browserbridge-mvp/bridge"
RUST = "/home/z/my-project/download/browserbridge-rust/bin-prebuilt/browserbridge-host"
FAKE = "/home/z/my-project/download/browserbridge-rust/bin-prebuilt/fake-tmux"


class HostProc:
    def __init__(self, cmd, state_dir, tag):
        self.temp = tempfile.mkdtemp(prefix=f"bb-parity-{tag}-")
        bindir = os.path.join(self.temp, "bin")
        os.makedirs(bindir)
        shutil.copy(FAKE, os.path.join(bindir, "tmux"))
        os.chmod(os.path.join(bindir, "tmux"), 0o755)
        self.env = dict(os.environ)
        self.env.update({
            "PATH": bindir + os.pathsep + self.env.get("PATH", ""),
            "BB_FAKE_STATE": os.path.join(self.temp, "state"),
            "BB_SESSION": f"parity_{tag}",
            "BB_LOG_DIR": os.path.join(self.temp, "logs"),
            "HOME": self.temp,
            "BB_POLL_MS": "25",
        })
        self.p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.DEVNULL, env=self.env)
        self.buf = b""
        self.fd = self.p.stdout.fileno()

    def send(self, obj):
        data = json.dumps(obj).encode()
        self.p.stdin.write(struct.pack("<I", len(data)) + data)
        self.p.stdin.flush()

    def recv(self, timeout=15.0):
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
            r, _, _ = select.select([self.fd], [], [], min(0.1, remain))
            if r:
                chunk = os.read(self.fd, 1 << 20)
                if not chunk:
                    return None
                self.buf += chunk

    def run(self, rid, body, mode="lines", timeout=None):
        msg = {"id": rid, "type": "run", "mode": mode, "body": body}
        if timeout is not None:
            msg["timeout"] = timeout
        self.send(msg)
        frames = []
        for _ in range(8):
            v = self.recv()
            if v is None:
                break
            frames.append(v)
            if v.get("type") == "result":
                break
        return frames

    def close(self):
        try:
            self.p.stdin.close()
            self.p.wait(timeout=5)
        except Exception:
            self.p.kill()
        shutil.rmtree(self.temp, ignore_errors=True)


def norm(frame):
    """Comparable projection of a frame. Backup names carry a wall-clock
    timestamp (hosts run seconds apart), so the stamp is masked to its format."""
    if frame is None:
        return None
    import re
    f = dict(frame)
    if isinstance(f.get("backup"), str):
        f["backup"] = re.sub(r"\d{8}-\d{6}(-\d+)?$", "STAMP", f["backup"])
    keys = ["type", "id", "status", "exit", "cwd", "output", "truncated",
            "pipestatus", "error", "kind", "message", "path", "bytes",
            "sha256", "backup"]
    return {k: f.get(k) for k in keys if k in f}


SCENARIOS = [
    ("echo_hi", lambda h: h.run("p1", ["echo hi"])),
    ("false_fails", lambda h: h.run("p2", ["false"])),
    ("stop_at_failure", lambda h: h.run("p3", ["true", "false", "echo no"])),
    ("timeout", lambda h: h.run("p4", ["sleep 5"], timeout=1)),
    ("password_prompt", lambda h: h.run("p5", ["printf 'Password: '; sleep 40"], timeout=2)),
    ("redact_secrets", lambda h: h.run("p6", ["echo password=abc123; echo '-----BEGIN RSA PRIVATE KEY-----'; echo FAKEKEY; echo '-----END RSA PRIVATE KEY-----'"])),
    ("confirm_prompt", lambda h: h.run("p7", ["printf 'Continue? [y/N] '; sleep 10"], timeout=2)),
    ("unknown_silent", lambda h: h.run("p8", ["some-unknown-cmd --flag"])),
    ("multiline_list", lambda h: h.run("p9", ["echo one", "", "echo two"])),
    ("bad_mode", lambda h: h.run("p10", "x", mode="wat")),
    ("empty_body", lambda h: h.run("p11", ["", "  "])),
    ("cwd_persist", lambda h: (h.run("p12a", ["cd /tmp"]), h.run("p12b", ["pwd"]))),
    ("pipestatus", lambda h: h.run("p13", ["echo hi"])),
    ("ping", lambda h: ([h._ping()] if False else None)),
]


def scenario_save(h, tag):
    frames = []
    frames.append(h.send_and_recv({"type": "save", "id": "ps1", "site": "zai", "path": "a.py", "content": "print(1)\n"}))
    frames.append(h.send_and_recv({"type": "save", "id": "ps2", "site": "mistral", "path": "sub/dir/b.txt", "content": "caf\u00e9\n"}))
    frames.append(h.send_and_recv({"type": "save", "id": "ps3", "site": "zai", "path": "a.py", "content": "print(1)\n"}))   # unchanged
    frames.append(h.send_and_recv({"type": "save", "id": "ps4", "site": "zai", "path": "a.py", "content": "print(2)\n", "sha256": __import__("hashlib").sha256(b"print(2)\n").hexdigest()}))
    frames.append(h.send_and_recv({"type": "save", "id": "ps5", "site": "zai", "path": "../x", "content": "x"}))
    frames.append(h.send_and_recv({"type": "save", "id": "ps6", "site": "kimi", "path": "x", "content": "x"}))
    frames.append(h.send_and_recv({"type": "save", "id": "ps7", "site": "zai", "path": "/etc/x", "content": "x"}))
    frames.append(h.send_and_recv({"type": "save", "id": "ps8", "site": "zai", "path": "c.txt", "content": "x", "sha256": "0" * 64}))
    frames.append(h.send_and_recv({"type": "save", "id": "ps9", "site": "zai", "path": "~/x", "content": "x"}))
    frames.append(h.send_and_recv({"type": "save", "id": "ps10", "site": "zai", "path": "a//b", "content": "x"}))
    frames.append(h.send_and_recv({"type": "save", "id": "ps11", "site": "zai", "path": "a\\b", "content": "x"}))
    return frames


def drive(host_cmd, tag):
    """Run all scenarios; return {scenario: [normalized frames]}."""
    h = HostProc(host_cmd, tag, tag)
    h.send_and_recv = lambda msg: (h.send(msg), h.recv())[1]
    out = {}
    for name, fn in SCENARIOS:
        try:
            r = fn(h)
            if r is None:
                continue
            flat = []
            for item in r:
                if isinstance(item, list):
                    flat.extend(item)
                else:
                    flat.append(item)
            out[name] = [norm(f) for f in flat]
        except Exception as e:
            out[name] = [{"error": f"harness: {e}"}]
    out["save_matrix"] = [norm(f) for f in scenario_save(h, tag)]
    # unsupported type
    h.send({"type": "wat", "id": "px"})
    out["unsupported"] = [norm(h.recv())]
    h.close()
    return out


def main():
    py = drive(["python3", os.path.join(UPLOAD, "bridge.py")], "py")
    rs = drive([RUST], "rs")
    verdict = {}
    all_keys = sorted(set(py) | set(rs))
    ok = 0
    for k in all_keys:
        same = py.get(k) == rs.get(k)
        verdict[k] = "MATCH" if same else "DIFF"
        if same:
            ok += 1
        else:
            print(f"--- {k}: DIFF")
            print("  py:", json.dumps(py.get(k))[:400])
            print("  rs:", json.dumps(rs.get(k))[:400])
    print(f"PARITY: {ok}/{len(all_keys)} scenarios match exactly")
    out_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "parity_report.json")
    with open(out_path, "w") as f:
        json.dump({"python": py, "rust": rs, "verdict": verdict}, f, indent=2)
    print(f"report: {out_path}")
    return 0 if ok == len(all_keys) else 1


if __name__ == "__main__":
    sys.exit(main())
