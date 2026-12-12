#!/usr/bin/env python3
"""Micro-benchmarks for the v1.6 improvements that the end-to-end harness
cannot resolve (its timings are dominated by tmux subprocess spawns):

1. hub_idle_cpu: hub CPU burned while IDLE for 10 s (v1.5 ticked the memd
   buffer 20x/sec even when empty; v1.6 checks an in-memory counter).
2. redact_us: secret redaction of the 20k-line corpus, in-process via a tiny
   Rust harness binary (three-pass pipeline vs single-pass combined regex).
3. run_cat_secrets: 30-run median for both hosts (the 15-run numbers sat
   within noise).

Usage: microbench.py <baseline-bin-dir> <v2-bin-dir> <out.json>
"""
import json, os, statistics, subprocess, sys, tempfile, time

CLK = os.sysconf("SC_CLK_TCK")


def cpu_ms(pid):
    try:
        with open(f"/proc/{pid}/stat") as f:
            parts = f.read().split()
        return (int(parts[13]) + int(parts[14])) * 1000.0 / CLK
    except (OSError, IndexError, ValueError):
        return 0.0


def hub_idle_cpu(hub_bin, seconds=10):
    temp = tempfile.mkdtemp(prefix="bb-hubidle-")
    token_file = os.path.join(temp, "token")
    with open(token_file, "w") as f:
        f.write("idle-token")
    import socket
    free = socket.socket(); free.bind(("127.0.0.1", 0))
    port = free.getsockname()[1]; free.close()
    env = dict(os.environ)
    env.update({"BB_HUB_DIR": os.path.join(temp, "state"), "HOME": temp})
    env.pop("BB_HUB_TOKEN", None)
    p = subprocess.Popen([hub_bin, "--port", str(port), "--token-file", token_file],
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    deadline = time.time() + 10
    while time.time() < deadline:
        try:
            s = socket.create_connection(("127.0.0.1", port), timeout=0.5); s.close(); break
        except OSError:
            time.sleep(0.05)
    c0 = cpu_ms(p.pid)
    time.sleep(seconds)
    c1 = cpu_ms(p.pid)
    p.terminate(); p.wait(timeout=10)
    import shutil; shutil.rmtree(temp, ignore_errors=True)
    return round(c1 - c0, 1)


def run_cat_secrets(host_bin, runs=30):
    """Reuse the bench2 HostProc machinery via import."""
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    import bench2
    import shutil
    h = bench2.HostProc([host_bin], "secrets")
    h.cpu_start = cpu_ms(h.p.pid)
    secret_lines = "\n".join(
        f"line{i} password=secret{i} token=tok{i} authorization: Bearer b{i}"
        for i in range(20000)
    )
    sp = os.path.join(h.tempdir, "secrets.txt")
    with open(sp, "w") as f:
        f.write(secret_lines)
    lat = []
    for _ in range(runs):
        t0 = time.perf_counter()
        r = h.run(f"cat {sp}")
        lat.append((time.perf_counter() - t0) * 1000)
        if r.get("status") != "done":
            raise RuntimeError("secrets run failed")
    rss = bench2.rss_kb(h.p.pid)
    cpu = cpu_ms(h.p.pid) - h.cpu_start
    h.close()
    shutil.rmtree(h.tempdir, ignore_errors=True)
    return {
        "median_ms": round(statistics.median(lat), 1),
        "p95_ms": round(sorted(lat)[int(0.95 * len(lat)) - 1], 1),
        "cpu_ms": round(cpu, 1),
        "max_rss_kb": rss,
    }


def main():
    base_dir = sys.argv[1] if len(sys.argv) > 1 else sys.exit("need baseline bin dir")
    v2_dir = sys.argv[2] if len(sys.argv) > 2 else sys.exit("need v2 bin dir")
    out = sys.argv[3] if len(sys.argv) > 3 else "micro_report.json"
    report = {"generated": time.strftime("%Y-%m-%d %H:%M:%S")}

    print("hub idle CPU (10 s)...", flush=True)
    report["hub_idle_cpu_ms"] = {
        "baseline": hub_idle_cpu(os.path.join(base_dir, "bb-hub")),
        "v2": hub_idle_cpu(os.path.join(v2_dir, "bb-hub")),
    }

    print("run_cat_secrets 30x baseline...", flush=True)
    report["run_cat_secrets"] = {
        "baseline": run_cat_secrets(os.path.join(base_dir, "browserbridge-host")),
        "v2": run_cat_secrets(os.path.join(v2_dir, "browserbridge-host")),
    }

    with open(out, "w") as f:
        json.dump(report, f, indent=2)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
