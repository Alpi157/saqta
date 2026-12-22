# Security

## Report a vulnerability

Please don't open a public issue for a security problem. Report it privately
through GitHub: on the repository's **Security** tab, choose
**Report a vulnerability**. You'll get a reply as soon as possible, and credit
in the release that fixes it, if you want it.

Include what you did, what happened and what you expected, the Saqta version
(`saqta --version`) and the output of `saqta doctor`. Leave secrets out, and
don't send files from your store: it holds copies of your files.

## Supported versions

Saqta is in alpha. Fixes go into the latest release only.

## What counts

Saqta is built for a careless agent, not a hostile program (see
[Safety and limits](docs/explanation/safety-and-limits.md)). These are
security problems:

- an agent's command changes Saqta's store, its settings or your agent
  settings, despite [R0](docs/reference/rules.md#r0-saqtas-own-files),
- a command releases or dismisses a hold without a person,
- other users can read the store, or Saqta writes your data outside it,
- undo or cleanup destroys data it should have kept,
- the install script or a release binary does something other than it says.

Ways a determined program can get around supervision are known limits, not
vulnerabilities. Still tell us about one that seems easy for an agent to hit
by accident.
