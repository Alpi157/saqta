# A moved file is judged by its first name

## Context

`mv .env build/ && rm -rf build` lost the file without a word, because capture went by its name at that moment. `mv node_modules old && rm -rf old` was stopped by R1. This refines 0027, 0038 and 0061.

## Decision

- R1's count, the other rules, the kept notice and cleanup judge a file by the name it had when the command started. What the command made is judged by its current name.
- So a file under the temp folder stays outside the rules, except one that was somewhere else when the command started.
- The file, or something the command made, is at its last name: it was moved or edited.
- Otherwise, the command made something at its first name: that is an overwrite.
- Otherwise the command deleted it.
- Git is asked where the repository's folder is now.
- Capture notes a file that tools don't rebuild as `ordinary`. Later, a cache folder can have its name.

## Alternatives considered

- Any file at the first name counts. That matches a plain `mv n1 f`, but loosens R2 more than this needs.
- Hold if either name says so. Moving `node_modules` aside would still be stopped.

## Consequences

- `mv f z; mv n1 f; rm z` is held, while `mv n1 f` alone gives the kept notice.
- With the person's edits in `dist` and a `dist.new` from an earlier command, `mv dist old && mv dist.new dist && rm -rf old` is held. `rm -rf dist && mv dist.new dist` gives the kept notice.
- `mv f z; mv n1 z` over an edit in `f` is held now, like `rm f; mv n1 z`.
