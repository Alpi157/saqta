#!/usr/bin/env python3
"""Measure the ownership history load (F26, ADR 0042).

Makes a sandbox store with SESSION real commands of one session and enough
cloned commands of another session to reach TOTAL, then runs agent commands
that need an owner and prints the ownership time Saqta recorded
(ownership-stats.json: micros covers loading the history and the tests),
and the whole command's wall time, which includes a one-time list rebuild.

Usage: scripts/history-load.py SAQTA_BINARY LABEL
Fixtures go under target/saqta-tests/history-load-LABEL.
"""
import json
import os
import shutil
import subprocess
import sys
import time

TOTAL = int(os.environ.get("TOTAL", "5000"))
SESSION = int(os.environ.get("SESSION", "50"))
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def main():
    binary, label = os.path.abspath(sys.argv[1]), sys.argv[2]
    fixture = os.path.join(REPO, "target/saqta-tests", "history-load-" + label)
    if os.path.isdir(fixture):
        shutil.rmtree(fixture)
    env = {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"}
    for key in ["HOME", "SAQTA_HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME"]:
        env[key] = os.path.join(fixture, key)
        os.makedirs(env[key])
    home = env["SAQTA_HOME"]
    project = os.path.join(env["HOME"], "project")
    os.makedirs(project)

    def run(argv, check=True):
        return subprocess.run(argv, cwd=project, env=env, check=check, capture_output=True)

    run(["git", "--no-optional-locks", "init", "-q"])
    session = ["--session", "measured"]
    # Real session commands: each creates one untracked note.
    for i in range(SESSION - 1):
        run([binary, "exec", *session, "-c", f"printf 'note {i}\\n' > n{i}.md"])
    # Clones of another session's command fill the store.
    template = os.path.join(home, "cmd", "1")
    with open(os.path.join(template, "meta")) as f:
        meta = json.load(f)
    for i in range(SESSION, TOTAL):
        folder = os.path.join(home, "cmd", str(i))
        shutil.copytree(template, folder)
        meta.update(id=i, session="other")
        with open(os.path.join(folder, "meta"), "w") as f:
            json.dump(meta, f)
    with open(os.path.join(home, "next-id"), "w") as f:
        f.write(f"{TOTAL}\n")
    print(f"label={label} binary={binary} store={TOTAL} commands, session={SESSION}")

    def measured(name, text):
        started = time.monotonic()
        run([binary, "exec", *session, "-c", text], check=False)
        wall = (time.monotonic() - started) * 1000
        ids = sorted(int(n) for n in os.listdir(os.path.join(home, "cmd")) if n.isdigit())
        with open(os.path.join(home, "cmd", str(ids[-1]), "ownership-stats.json")) as f:
            stats = json.load(f)
        print(f"{name}: whole command {wall:.0f} ms, ownership {stats['micros'] / 1000:.1f} ms, "
              f"commands read {stats['stats']['commands_read']}, queries {stats['stats']['queries']}")

    sessions = os.path.join(home, "sessions")
    if os.path.isdir(sessions):
        # A store from before the lists: the first load scans once.
        os.remove(os.path.join(sessions, ".complete"))
        for name in os.listdir(sessions):
            os.remove(os.path.join(sessions, name))
        measured("first load (builds the lists)", "rm n0.md")
    for k in range(1, 4):
        measured(f"load {k}", f"rm n{k}.md")


if __name__ == "__main__":
    main()
