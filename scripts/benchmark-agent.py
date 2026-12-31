#!/usr/bin/env python3
"""Benchmark Tauri's local index against generated data. No installed clients."""
import argparse
import json
import os
from pathlib import Path
import re
import resource
import statistics
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def binary():
    result = subprocess.run(
        ["cargo", "test", "--locked", "--features", "custom-protocol", "--lib",
         "--no-run", "--message-format=json"],
        cwd=ROOT / "desktop/src-tauri", stdout=subprocess.PIPE, text=True, check=True,
    )
    files = [obj["executable"] for line in result.stdout.splitlines()
             if (obj := json.loads(line)).get("executable") and obj["profile"]["test"]]
    path, = files
    return Path(path)


def fixture(home):
    count = 0
    for client in (".pi", ".omp"):
        sessions = home / client / "agent/sessions"
        sessions.mkdir(parents=True)
        for session in range(100):
            with (sessions / f"{session}.jsonl").open("w") as log:
                for event in range(500):
                    count += 1
                    payload = {
                        "type": "message", "id": str(count),
                        "timestamp": f"{2025 + session % 2}-{1 + session % 12:02}-03T{event % 24:02}:00:00Z",
                        "message": {
                            "role": "assistant", "responseId": f"fixture-{count}",
                            "model": f"model/{event % 5}",
                            "usage": {"input": 10000, "output": 6000, "cacheRead": 3000,
                                      "cacheWrite": 1000, "totalTokens": 20000},
                        },
                    }
                    log.write(json.dumps(payload, separators=(",", ":")) + "\n")
    print(f"events={count} tokens={count * 20000}", flush=True)


def run(exe, repeat):
    # Start a separate harness after compiling to exclude compiler RSS.
    with tempfile.TemporaryDirectory() as directory:
        home = Path(directory)
        fixture(home)
        # Pass only generated roots to both normally ignored test harnesses.
        env = {"HOME": directory, "TMPDIR": directory, "TZ": "UTC",
               "O2A_BENCH_EXPECTED_TOKENS": "2000000000"}
        usage = subprocess.check_output(
            [exe, "agents::collect::tests::installed_sources", "--ignored", "--exact", "--nocapture"],
            text=True, cwd=home, env=env,
        )
        if "1 passed" not in usage or usage.count("events=50000 tokens=1000000000") != 2:
            raise RuntimeError(usage)
        print(usage.strip())
        readings = []
        for _ in range(repeat):
            output = subprocess.check_output(
                [exe, "agents::local::benchmark_installed_source_scans",
                 "--ignored", "--exact", "--nocapture"],
                text=True, cwd=home, env=env,
            )
            if "1 passed" not in output or "adapter_count=2 " not in output or "Bool(true)" in output:
                raise RuntimeError(output)
            print(output.strip())
            readings.append(dict(re.findall(r"(\w+_(?:ms|us))=(\d+)", output)))
        rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
        print("medians", {k: statistics.median(int(row[k]) for row in readings)
                          for k in readings[0]}, "peak_rss_mib",
              round(rss / (1024 ** 2 if sys.platform == "darwin" else 1024), 1))


if __name__ == "__main__":
    if os.name != "posix":
        sys.exit("Use Linux or macOS to isolate HOME.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--repeat", type=int, default=3)
    args = parser.parse_args()
    if args.binary:
        run(args.binary.resolve(), args.repeat)
    else:
        os.execv(sys.executable, [sys.executable, __file__, "--binary", str(binary()),
                                  "--repeat", str(args.repeat)])
