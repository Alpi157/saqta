#!/usr/bin/env python3
"""Time Claude Code file-tool hooks: PreToolUse and PostToolUse for one Edit.

Each run opens a call on a 256 KiB file (PreToolUse keeps a copy), replaces the
file as Claude Code does, then closes the call (PostToolUse observes and
journals). Everything runs in a fresh folder under target/, with its own
SAQTA_HOME and HOME. Usage: scripts/file-tool-hooks.py [RUNS]
"""
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parent.parent
BIN = Path(os.environ.get('SAQTA_BIN', ROOT / 'target/release/saqta'))
RUNS = int(sys.argv[1]) if len(sys.argv) > 1 else 20
SIZE = 256 * 1024

base = ROOT / 'target/file-tool-hooks'
if base.exists():
    shutil.rmtree(base)
project = base / 'project'
project.mkdir(parents=True)
env = {'PATH': os.environ.get('PATH', '/usr/bin:/bin')}
for key in ('HOME', 'XDG_DATA_HOME', 'XDG_CONFIG_HOME', 'XDG_STATE_HOME', 'SAQTA_HOME'):
    path = base / key
    path.mkdir()
    env[key] = str(path)
transcript = base / 'session.jsonl'
transcript.write_text('')


def hook(payload):
    data = json.dumps(payload).encode()
    start = time.perf_counter()
    done = subprocess.run([str(BIN), 'hook', 'claude'], input=data, env=env,
                          cwd=project, capture_output=True)
    elapsed = time.perf_counter() - start
    if done.returncode != 0 or done.stdout or done.stderr:
        raise SystemExit(f'unexpected hook output: {done}')
    return elapsed * 1000


common = {'session_id': '00000000-0000-4000-8000-0000000000ff', 'cwd': str(project),
          'transcript_path': str(transcript), 'permission_mode': 'default'}
pre_times, post_times = [], []
for run in range(RUNS):
    target = project / f'file-{run}.txt'
    target.write_bytes(b'a' * (SIZE - 1) + b'\n')
    call = dict(common, tool_name='Edit', tool_use_id=f'toolu_measure{run:03}',
                tool_input={'file_path': str(target), 'old_string': 'a', 'new_string': 'b'})
    pre_times.append(hook(dict(call, hook_event_name='PreToolUse')))
    temp = target.with_name('.' + target.name + '.tmp')
    temp.write_bytes(b'b' + b'a' * (SIZE - 2) + b'\n')
    os.chmod(temp, 0o644)
    os.rename(temp, target)
    response = {'filePath': str(target), 'originalFile': 'a' * (SIZE - 1) + '\n'}
    post_times.append(hook(dict(call, hook_event_name='PostToolUse', tool_response=response)))

kernel = os.uname()
print(f'binary {BIN}; {RUNS} runs; file {SIZE} bytes; kernel {kernel.release}; machine {kernel.machine}')
for name, times in (('PreToolUse', pre_times), ('PostToolUse', post_times)):
    print(f'{name}: median {statistics.median(times):.1f} ms, max {max(times):.1f} ms')
shutil.rmtree(base)
