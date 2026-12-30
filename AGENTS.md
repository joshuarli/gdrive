# gdrive

Agent-first Google Drive transfer CLI. Read the
[Fleet Creed](https://github.com/laputa-systems/stuff/blob/main/docs/charter.md) before design
work.

- [CLI contract](docs/cli-contract.md): operands, JSON, exit codes and guarantees. Consumers
  depend on it, so change it deliberately.
- [Design](docs/design.md): state files, resumable uploads, and what gdrive will not become.
- [Development](docs/development.md): build, test, release and live qualification.
- [work/tickets](work/tickets): open work.

Rules:

- No filesystem mount of any kind, background service, other cloud, S3 protocol, async runtime
  or Google SDK.
- Never print credentials, upload session URLs or local paths in output, errors or receipts.
- Only `login` may open a browser or need a person.
- Tests use the loopback Drive in `tests/e2e`. A live Drive test needs the owner's approval.
- Public evidence uses no real account, OAuth client, project or Drive object identifiers.
