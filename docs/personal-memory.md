# Personal memory deployment

This deployment runs `itc-memory` with PostgreSQL at `127.0.0.1:6432` on the Docker host. The Compose project is `personal-memory`, with cluster storage in the checkout's `postgres/data` directory by default. Override the location with an absolute `PERSONAL_MEMORY_DATA` path. The application connects as the non-superuser `personal_memory` to the database of the same name.

## Set up or upgrade

Run these commands from the checkout on the Docker host. To bind the operator script to a specific machine, set `PERSONAL_MEMORY_HOST` to that machine's short hostname in your local environment.

```sh
scripts/personal-db.sh init
scripts/personal-db.sh check
scripts/personal-db.sh up
cargo install --locked --path crates/itc-memory-cli
cargo install --locked --path crates/itc-memory-mcp
itc-memory database migrate
itc-memory database status
```

`init` keeps existing passwords and creates missing ones in `~/.config/personal-memory` with private permissions. It creates the standard CLI configuration at `~/.config/itc-memory/.env` if absent. PostgreSQL uses the operator credentials when it initializes a fresh cluster. Changing files alone does not rotate existing roles. Back up before upgrades. See `scripts/personal-db.sh status` for container health. If Docker Hub is unavailable, transfer the matching `postgres:18-alpine` image from a machine that has it with `docker image save` and `docker image load` over SSH.

## Work with records

Run `itc-memory memory --help` on the deployment host. Commands under `itc-memory memory` return JSON. For remote use, run `ssh -T personal-memory-host 'exec "$HOME/.cargo/bin/itc-memory" memory --help'` and send record JSON through stdin for writes. New databases get the three memory tables and the history view from the initial schema.

An earlier personal installation that applied `20261207000000` still has the same schema, but its SQLx ledger uses the previous baseline checksum. Before reconciling such a ledger, back up the personal database and compare its schema with a clean install from this branch. Leave the existing ITC database on its own branch and migration history.

- Use `create <kind>` with `title`, `body` and `provenance`. Provenance has a `kind` (`user_statement`, `conversation`, `document`, `observation` or `ai_inference`) and optional `reference` and `note`. Use `verification: "inferred"` with `ai_inference`. Optional fields include `sensitivity` (`private` or `restricted`), `status`, `tags`, `priority` (0–5), `event_on`, `due_on`, `follow_up` and `links` (objects with `target` UUID and `relation`).
- Use `show ID` for the current version and `history ID` for all versions. Give `revise ID --version N` a JSON object with only the fields to change. Omitted fields and links stay as they were. An explicit `[]` clears an array and `null` clears optional fields such as dates. To mark a record superseded, set its status and link the replacement with a relation such as `superseded_by`.
- `recorded_at` is the database timestamp of a revision. `valid_from` (inclusive) and `valid_until` (exclusive) describe when the information applies. Use YYYY-MM-DD for validity, event and due dates. With `--as-of DATE`, search and context choose the latest recorded revision whose validity window covers that date. A missing `valid_from` starts on the revision's UTC recording date. A correction recorded later can therefore apply to an earlier date if its validity explicitly starts there. Restricted records remain restricted in historical search.
- `context` needs no query. It groups active records by kind, excludes restricted records and inferences, and otherwise uses current revisions valid today. Query-free results take one candidate from each kind before considering a second from any kind. Use `--limit`, `--max-bytes`, `--kind` or `--as-of` to scope the overview. Records are returned whole within the budget. The output reports when records were omitted.
- `search` accepts text and filters such as `--kind objective`, `--tag finance`, `--verification inferred` or `--related-to ID --relation contradicts`. Results are paginated as `records` and `next_offset`. Pass `--offset` with that value to continue and keep the same filters. `follow-ups` uses the same paging format and lists active tasks with a due date or follow-up flag. Both require `--include-restricted` to show restricted matches.
- Search uses PostgreSQL full text by default. Use `search "QUERY" --mode semantic` to rank by embedding similarity. This uses local Ollama at `127.0.0.1:11434` with `nomic-embed-text`. PostgreSQL keeps derived document embeddings keyed by revision and model digest, so later searches and pages reuse them. The query vector is generated per request. Set `ITC_MEMORY_EMBEDDING_PORT` to override the local port.
- Store financial, professional and relationship details only as needed. Put ITC project URLs or identifiers in the source or body instead of copying ITC data. Keep passwords, private keys and tokens out of records. A restricted label scopes broad results, while an authorized user can still read a record by ID or explicitly export it.
- Use `export --include-restricted` for all revisions. Use `delete ID --confirm` to remove a record, its revisions and links to it from other revisions. Review related records for any residual mentions in free text.

## Connect coding agents over SSH

The [workspace MCP configuration](../.vscode/mcp.json) registers `personal-memory` in VS Code. Configure `personal-memory-host` in your local SSH configuration with the actual hostname and username. The launcher uses that alias without forwarding any ports. To use both servers in another workspace, copy its `personal-memory` entry next to the existing `itc-memory` entry.

The remote MCP exposes `get_cli_help` from the standard `itc-memory-mcp` binary. Both binaries are installed in `~/.cargo/bin` on the deployment host.

## Backup and recovery

`scripts/personal-db.sh backup` creates a private PostgreSQL dump under `~/.config/personal-memory/backups`. Store copies securely and apply your retention policy. Record deletion does not remove older dumps. Dispose of affected backups under that policy, and reapply any subsequent deletions before returning a restored copy to service.

Use `scripts/personal-db.sh restore-test DUMP personal_restore_check` to restore to a fresh scratch database on the personal PostgreSQL instance. The command refuses to overwrite an existing database. To recover service, verify the dump in a scratch instance, stop the personal service, preserve the current cluster directory, and initialize a fresh independent cluster before restoring the verified dump into its empty `personal_memory` database as `personal_memory`. Check migration status and record counts before reconnecting clients.

## Database integration checks

Set `PERSONAL_MEMORY_TEST_HOME` to the home of an isolated test instance and `PERSONAL_MEMORY_TEST_PORT` to its non-production PostgreSQL port. Run `cargo test --locked -p itc-memory-cli --test personal_cli -- --ignored`. This requires local Ollama for the semantic test. To run only database and CLI lifecycle assertions, add `personal_cli_lifecycle` after `--` alongside `--ignored`. Explicit runs fail if the scratch database configuration is missing.
