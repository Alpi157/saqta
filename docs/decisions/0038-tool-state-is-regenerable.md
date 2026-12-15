# Tool state in the home folder is regenerable, by one definition

## Context

npm rotates its debug logs in `~/.npm/_logs` and rewrites
`~/.npm/_update-notifier-last-checked` on most runs. Outside a repository
every such change counted as the person's, so dogfood session 2 printed
"kept N edited files" after many commands, and session 3 did after command
241. gc also had its own list. It matched build folder names anywhere in the
absolute path, so a project inside `~/build/` lost its copies after one day.

## Decision

`src/regenerable.rs` is the only definition. Capture records its verdict in
each effect, the rules and the kept notice skip regenerable changes, and gc
collects a copy early when capture's verdict or the same definition for the
command's project says so. Named folders (`node_modules`, `target`, `.cache`
and others) count below the project root, or below the home folder outside
the project. A fixed list of tool caches, logs and downloads counts below the
canonical home folder, matched by whole path components: `.npm`, pnpm's store,
Yarn Berry's cache, Cargo's registry and git checkouts, rustup's toolchains
and downloads, uv-managed Pythons, Bun's cache, Go's module cache, Gradle and
Maven caches and `.node-gyp`. `$XDG_CACHE_HOME` counts too.

Folders of installed tools stay the person's even when they contain a named
folder: `.cargo/bin`, `.local/bin`, PNPM_HOME, uv tools, `.npm-global`.
`~/.claude`, `~/.codex`, the Saqta store and config are never regenerable.

## Alternatives considered

Narrowing `config_file` would not have helped: outside a repository nothing
is ignored, so it was never the cause. Matching names like `.npm` anywhere
would also match `~/.npmrc` or a person's folder.

## Consequences

A person's own file inside a listed folder is treated as tool state. The list
needs care as tools change their layouts.
