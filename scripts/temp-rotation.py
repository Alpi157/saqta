#!/usr/bin/env python3
"""Measure temp-root cost with a pytest-like basetemp rotation (ADR 0040).

Each run creates pytest-of-<user>/pytest-N with FILES small files, points
pytest-current at it and deletes pytest-(N-3), as pytest's basetemp does.
Runs go back to back with no saqta CLI command between them. Store size is
read with du, never with saqta, so no CLI collection starts.

Usage: scripts/temp-rotation.py SAQTA_BINARY|none LABEL [RUNS]
Needs a debug build: SAQTA_TEST_TEMP_ROOT is debug-only. Fixtures go under
target/saqta-tests/temp-rotation-LABEL.
"""
import os
import shutil
import subprocess
import sys
import time

FILES = int(os.environ.get("FILES", "30000"))
SIZE = 4096
KEEP = 3
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

MIMIC = r'''
import os, sys
root, user, files, size, keep = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4]), int(sys.argv[5])
base = os.path.join(root, "pytest-of-" + user)
os.makedirs(base, exist_ok=True)
runs = [int(n[7:]) for n in os.listdir(base) if n.startswith("pytest-") and n[7:].isdigit()]
n = max(runs, default=-1) + 1
run = os.path.join(base, "pytest-%d" % n)
os.mkdir(run)
payload = b"x" * size
for t in range(files // 1000 + (files % 1000 > 0)):
    d = os.path.join(run, "test_case_%d0" % t)
    os.mkdir(d)
    for i in range(min(1000, files - t * 1000)):
        with open(os.path.join(d, "f%d" % i), "wb") as f:
            f.write(payload)
current = os.path.join(base, "pytest-current")
if os.path.lexists(current):
    os.unlink(current)
os.symlink(run, current)
old = os.path.join(base, "pytest-%d" % (n - keep))
if os.path.isdir(old):
    for top, dirs, names in os.walk(old, topdown=False):
        for name in names:
            os.unlink(os.path.join(top, name))
        for name in dirs:
            os.rmdir(os.path.join(top, name))
    os.rmdir(old)
'''


def du(*paths):
    existing = [p for p in paths if os.path.exists(p)]
    if not existing:
        return 0
    out = subprocess.run(["du", "-sb", "-c", *existing], capture_output=True, text=True)
    return int(out.stdout.strip().splitlines()[-1].split()[0])


def collector_idle(home):
    if os.path.exists(os.path.join(home, "temp-rotation-pending")):
        return False
    lock = os.path.join(home, "gc.lock")
    if not os.path.exists(lock):
        return True
    return subprocess.run(["flock", "-n", lock, "true"]).returncode == 0


def main():
    binary, label = sys.argv[1], sys.argv[2]
    if binary != "none":
        binary = os.path.abspath(binary)
    runs = int(sys.argv[3]) if len(sys.argv) > 3 else 20
    fixture = os.path.join(REPO, "target/saqta-tests", "temp-rotation-" + label)
    if os.path.isdir(fixture):
        shutil.rmtree(fixture)
    env = {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"}
    for key in ["HOME", "SAQTA_HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME"]:
        env[key] = os.path.join(fixture, key)
        os.makedirs(env[key])
    temp = os.path.join(fixture, "tmp")
    project = os.path.join(env["HOME"], "project")
    os.makedirs(temp)
    os.makedirs(project)
    env["SAQTA_TEST_TEMP_ROOT"] = temp
    mimic = os.path.join(fixture, "mimic.py")
    with open(mimic, "w") as f:
        f.write(MIMIC)
    command = ["python3", mimic, temp, "user", str(FILES), str(SIZE), str(KEEP)]
    home = env["SAQTA_HOME"]
    print(f"label={label} binary={binary} files={FILES} size={SIZE} keep={KEEP} runs={runs}")
    print(f"rules={'default (on)' if binary != 'none' else 'n/a'} temp_root={temp}")
    times = []
    for n in range(1, runs + 1):
        start = time.monotonic()
        if binary == "none":
            subprocess.run(command, cwd=project, env=env, check=True)
        else:
            subprocess.run([binary, "exec", "--", *command], cwd=project, env=env, check=True)
        elapsed = time.monotonic() - start
        times.append(elapsed)
        line = f"run {n}: {elapsed:.2f}s"
        if n in (1, 5, 20) and binary != "none":
            now = du(home + "/cmd", home + "/q", home + "/holds")
            q_now = du(home + "/q")
            deadline = time.monotonic() + 600
            while not collector_idle(home) and time.monotonic() < deadline:
                time.sleep(0.2)
            settled = du(home + "/cmd", home + "/q", home + "/holds")
            q_settled = du(home + "/q")
            line += (f"; store {now/1e6:.1f} MB (q {q_now/1e6:.1f} MB),"
                     f" settled {settled/1e6:.1f} MB (q {q_settled/1e6:.1f} MB)")
        print(line, flush=True)
    steady = sorted(times[3:]) if len(times) > 3 else sorted(times)
    print(f"median run (runs 4..{runs}, with deletes): {steady[len(steady)//2]:.2f}s")


if __name__ == "__main__":
    main()
