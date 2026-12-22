# Upgrade or remove Saqta

## See which version you have

```console
$ saqta --version
saqta 0.1.0-alpha.3
```

## Upgrade

Each release has its own install line, on the
[releases page](https://github.com/Alpi157/saqta/releases). Run the new one,
for example:

```sh
curl -fsSL https://github.com/Alpi157/saqta/releases/download/v0.1.0-alpha.3/install.sh | sh
```

The script replaces `~/.local/bin/saqta` in one step, so a command that is
running keeps working. Your kept versions, holds and settings stay as they are.
Afterwards, run `saqta doctor` in each protected project. If it tells
you to run `saqta init`, do that there. Coming from 0.1.0-alpha.1 or
0.1.0-alpha.2, every project set up for Claude Code needs it once.

The script also takes a version, as in `sh install.sh 0.1.0-alpha.3`, and
`SAQTA_INSTALL_DIR=FOLDER` installs somewhere other than `~/.local/bin`.

## Check a download yourself

The install script checks the download against the release's `SHA256SUMS`
before it installs anything. To also check that the binary was built by this
repository's release workflow, use the [GitHub CLI](https://cli.github.com),
version 2.49 or newer:

```sh
gh attestation verify ~/.local/bin/saqta --repo Alpi157/saqta
```

## Remove Saqta

Do these steps in your own terminal. Saqta refuses agent commands that touch
its store or settings, so the agent can't do them for you.

1. Take Saqta out of every project:

   ```console
   $ saqta uninstall --all
   Removed Saqta changes from /home/you/shop/.claude/settings.local.json
   Removed Saqta changes from /home/you/shop/.git/info/exclude
   Removed project /home/you/shop (Claude Code)
   Removed /home/you/.local/share/saqta/bin/claude-shell
   If you moved or copied a project after setting it up, run saqta uninstall inside it too.
   ```

   It names each project and goes on past one it must refuse. If it refused
   any, it says why and exits with an error. Fix what it names, then run it
   again.
2. Restart Claude Code in those projects.
3. Delete the program:

   ```sh
   rm ~/.local/bin/saqta
   ```

4. When you're sure you need none of the kept versions, delete the store.
   After this, nothing can be undone:

   ```sh
   rm -rf ~/.local/share/saqta
   ```

5. If you made a settings file, delete it too:

   ```sh
   rm -rf ~/.config/saqta
   ```

If you set `SAQTA_HOME` or `XDG_DATA_HOME`, the store is where that points. See [where Saqta keeps things](../reference/files.md).
