#!/usr/bin/env python3
"""How long commands and their undos take as the number of files grows.

  scripts/size.py <path to saqta> <files> [<files> ...] [--kinds a,b] [--cpus 0,1]

For each kind of bulk change and each size it prints the time of the bare
command, of the same command under Saqta, and of the undo, in seconds. Every
measurement gets its own folder under target/saqta-tests, with its own HOME and
its own store. Use a release build. Setup, checks and cleanup are not timed.
"""
import argparse
import os
import pathlib
import platform
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
PARENT = ROOT / 'target/saqta-tests'
SESSION = 'size'
# Every command walks the files in one order: 100 files in each folder.
NAMES = 'names = [f"d{i // 100}/f{i}" for i in range(N)]\n'


def python(text):
    return lambda n: ['python3', '-c', f'import os\nN = {n}\n{NAMES}{text}']


def shell(text):
    return lambda n: ['sh', '-c', text]


def files(root, n, text='committed {i}\n'):
    for i in range(n):
        path = root / f'd{i // 100}/f{i}'
        if i % 100 == 0:
            path.parent.mkdir(parents=True)
        path.write_text(text.format(i=i))


class Box:
    """One project with n files, its HOME and its store."""

    def __init__(self, saqta, cpus):
        PARENT.mkdir(parents=True, exist_ok=True)
        self.dir = pathlib.Path(tempfile.mkdtemp(prefix='size.', dir=PARENT))
        self.saqta, self.cpus = saqta, cpus
        self.env = {k: v for k, v in os.environ.items()
                    if not k.startswith(('SAQTA_', 'CLAUDE', 'GIT_'))}
        for key in ('HOME', 'XDG_DATA_HOME', 'XDG_CONFIG_HOME', 'XDG_STATE_HOME',
                    'XDG_CACHE_HOME', 'SAQTA_HOME'):
            path = self.dir / key
            path.mkdir()
            self.env[key] = str(path)
        self.project = self.dir / 'HOME/project'
        self.project.mkdir()
        self.git('init', '-q')
        self.git('config', 'user.name', 'Saqta')
        self.git('config', 'user.email', 'saqta@example.invalid')
        self.git('config', 'gc.auto', '0')

    def run(self, argv, ok=True):
        done = subprocess.run(
            argv, cwd=self.project, env=self.env, stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            preexec_fn=lambda: os.sched_setaffinity(0, self.cpus))
        if ok and done.returncode:
            raise SystemExit(f'{argv[:3]} ended with {done.returncode} in {self.dir}:\n'
                             + done.stdout.decode(errors='replace')[-2000:])
        return done

    def git(self, *args):
        return self.run(['git', '--no-optional-locks', *args])

    def commit(self):
        self.git('add', '-A')
        self.git('commit', '-qm', 'files')

    def under(self, argv):
        return self.run([self.saqta, 'exec', '--session', SESSION, '--', *argv])

    def undo(self, *args):
        return self.run([self.saqta, 'undo', *args])

    def tree(self):
        found = {}
        for folder, folders, names in os.walk(self.project):
            if '.git' in folders:
                folders.remove('.git')
            for name in names:
                path = pathlib.Path(folder, name)
                state = path.lstat()
                found[str(path)] = (state.st_mode, state.st_mtime_ns, path.read_bytes())
        return found

    def clean(self):
        shutil.rmtree(self.dir)


def timed(action, *args):
    os.sync()
    start = time.perf_counter()
    action(*args)
    return time.perf_counter() - start


class Kind:
    """A command, what the project holds before it, and how to undo it."""

    def __init__(self, about, command, setup=None, between=None, undo=('1',), exact=True):
        self.about, self.command, self.undo, self.exact = about, command, undo, exact
        self.setup = setup or (lambda box, n: committed(box, n))
        self.between = between or (lambda box, n: None)

    def bare(self, box, n):
        self.setup(box, n)
        return timed(box.run, self.command(n))

    def measure(self, box, n):
        self.setup(box, n)
        before = box.tree()
        command = timed(box.under, self.command(n))
        self.between(box, n)
        undo = timed(box.undo, *self.undo)
        if self.exact and box.tree() != before:
            raise SystemExit(f'the undo did not give the earlier tree back in {box.dir}')
        return command, undo


def committed(box, n):
    files(box.project / 't', n)
    box.commit()


def empty(box, n):
    for i in range(0, n, 100):
        (box.project / f't/d{i // 100}').mkdir(parents=True)


def copied(box, n):
    committed(box, n)
    shutil.copytree(box.project / 't', box.project / 'copy')
    box.commit()


def target(box, n):
    committed(box, n)
    for i in range(0, n, 100):
        (box.project / f'other/d{i // 100}').mkdir(parents=True)


def edited(box, n):
    committed(box, n)
    for i in range(n):
        (box.project / f't/d{i // 100}/f{i}').write_text(f'edited {i}\n')


def branches(box, n):
    committed(box, n)
    box.git('checkout', '-q', '-b', 'other')
    for i in range(n):
        (box.project / f't/d{i // 100}/f{i}').write_text(f'other {i}\n')
    box.commit()
    box.git('checkout', '-q', '-')


def outside(box, n):
    """A second name for every file, where no command looks."""
    committed(box, n)
    shutil.copytree(box.project / 't', box.dir / 'HOME/outside', copy_function=os.link)


def through_outside(box, n):
    for i in range(n):
        with open(box.dir / f'HOME/outside/d{i // 100}/f{i}', 'a') as file:
            file.write('changed through the other name\n')


def replaced(box, n):
    """What an editor does: a new file under each name."""
    for i in range(n):
        path = box.project / f't/d{i // 100}/f{i}'
        new = path.with_name(f'n{i}')
        new.write_text(f'by a person {i}\n')
        new.replace(path)


def first_undone(box, n):
    """Command 2 edits what command 1 moved, then command 1 is undone."""
    box.under(python('for p in names: open("other/" + p, "a").write("second\\n")')(n))
    box.undo('1', '--force')


def after_large(box, n):
    """Command 2 changes one file after the undo of command 1."""
    box.undo('1')
    box.under(['sh', '-c', 'echo more >> t/d0/f0'])


MOVE = python('for p in names: os.rename("t/" + p, "other/" + p)')
APPEND = python('for p in names:\n    with open("t/" + p, "a") as f: f.write("more\\n")')
SED = shell('find t -type f -print0 | xargs -0 sed -i s/committed/changed/')
KINDS = {
    'rename': Kind(
        'new files, each a temp file plus rename',
        python('for p in names:\n    with open("t/" + p + ".tmp", "w") as f: f.write("new\\n")\n'
               '    os.rename("t/" + p + ".tmp", "t/" + p)'),
        empty),
    'sed': Kind('sed -i on tracked files', SED),
    'rewrite': Kind(
        'rewrite tracked files in place',
        python('for p in names:\n    with open("t/" + p, "w") as f: f.write("rewritten\\n")')),
    'append': Kind('append to tracked files', APPEND),
    'recopy': Kind('rm -rf a folder and cp -r it again', shell('rm -rf t && cp -r copy t'), copied),
    'create': Kind(
        'create files',
        python('for p in names:\n    with open("t/" + p, "w") as f: f.write("new\\n")'), empty),
    'move': Kind('move files to another folder', MOVE, target),
    'mixed': Kind(
        'delete half, rewrite half',
        python('for i, p in enumerate(names):\n    if i % 2: os.unlink("t/" + p)\n'
               '    else:\n        with open("t/" + p, "w") as f: f.write("rewritten\\n")')),
    'link-rename': Kind(
        'cp -rl, then rename every link',
        python('os.system("cp -rl t u")\n'
               'for p in names: os.rename("u/" + p, "u/" + p + ".moved")')),
    'link-append': Kind(
        'cp -rl, then append through the links',
        python('os.system("cp -rl t u")\nfor p in names:\n'
               '    with open("u/" + p, "a") as f: f.write("more\\n")')),
    'stash': Kind('git stash over edited files', shell('git stash -q'), edited),
    'switch': Kind('git switch to another branch', shell('git switch -q other'), branches),
    'replaced': Kind(
        'append; another program replaces every file; undo --force',
        APPEND, between=replaced, undo=('1', '--force'), exact=False),
    'second': Kind(
        'move; command 2 appends; undo 1 --force; undo 2 --force (timed)',
        MOVE, target, first_undone, ('2', '--force'), exact=False),
    'one-after': Kind(
        'sed -i; undo it; change one file; undo that (timed)',
        SED, between=after_large, undo=('2',), exact=False),
    'kept-names': Kind(
        'delete; every kept file changes through another name; undo --force',
        shell('rm -rf t'), outside, through_outside, ('1', '--force'), exact=False),
}


def main():
    parser = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    parser.add_argument('saqta', type=pathlib.Path)
    parser.add_argument('sizes', type=int, nargs='+')
    parser.add_argument('--kinds', default=','.join(KINDS))
    parser.add_argument('--cpus', default='0,1')
    options = parser.parse_args()
    saqta = str(options.saqta.resolve(strict=True))
    cpus = {int(n) for n in options.cpus.split(',')}
    kinds = options.kinds.split(',')
    unknown = [kind for kind in kinds if kind not in KINDS]
    if unknown:
        parser.error(f'unknown kinds: {", ".join(unknown)}; known: {", ".join(KINDS)}')
    print(f'{saqta}\nkernel {platform.release()}, CPUs {options.cpus}, seconds\n')
    print(f'{"kind":<12} {"files":>6} {"bare":>8} {"saqta":>8} {"undo":>8}'
          f' {"ms/file":>8} {"undo/file":>9}')
    for name in kinds:
        kind, last = KINDS[name], None
        for n in options.sizes:
            box = Box(saqta, cpus)
            bare = kind.bare(box, n)
            box.clean()
            box = Box(saqta, cpus)
            command, undo = kind.measure(box, n)
            box.clean()
            growth = f'  command x{command / last[0]:.1f}, undo x{undo / last[1]:.1f}' if last else ''
            print(f'{name:<12} {n:>6} {bare:>8.3f} {command:>8.3f} {undo:>8.3f}'
                  f' {(command - bare) * 1000 / n:>8.3f} {undo * 1000 / n:>9.3f}{growth}', flush=True)
            last = command, undo
    print('\nms/file: what Saqta adds to the command, for each file. undo/file: the undo, for each file.')
    for name in kinds:
        print(f'  {name}: {KINDS[name].about}')


if __name__ == '__main__':
    sys.exit(main())
