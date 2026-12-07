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

Run `itc-memory memory --help` on the deployment host. Commands under `itc-memory memory` return JSON. For remote use, run `ssh -T personal-memory-host 'exec "$HOME/.cargo/bin/itc-memory" memory --help'` and send record JSON through stdin for writes.

- Use `create <kind>` with a JSON object containing `title`, `body` and `source`. A source identifies where the information came from. Optional fields include `verification` (`unverified`, `verified`, `inferred`), `sensitivity` (`private`, `restricted`), `status` (`active`, `completed`, `outdated`, `superseded`), `tags`, `priority` (0–5), `event_on` and `due_on` (YYYY-MM-DD), `follow_up` and `links` (objects with `target` UUID and `relation`).
- Use `show ID` to retrieve a full current record. Supply a complete replacement on stdin to `revise ID --version N`, omitting output metadata (`id`, `kind`, `version`, `current`, `created_at`, `changed_at`). Keep fields and links that still apply. `history ID` shows every version. To mark a record superseded, set its status and link the replacement with a relation such as `superseded_by`.
- Use `search` with text or filters such as `--kind objective`, `--tag finance`, `--status outdated` or `--verification inferred`. Use `--related-to ID --relation contradicts` for explicitly recorded contradictions. Search uses PostgreSQL full-text matching. `context QUERY` returns up to six active, non-restricted excerpts and excludes inferences. `follow-ups` lists active tasks with a due date or follow-up flag. Search and follow-ups require `--include-restricted` to show restricted matches.
- Store financial, professional and relationship details only as needed. Put ITC project URLs or identifiers in the source or body instead of copying ITC data. Keep passwords, private keys and tokens out of records. A restricted label scopes broad results, while an authorized user can still read a record by ID or explicitly export it.
- Use `export --include-restricted` for all revisions. Use `delete ID --confirm` to remove a record, its revisions and links to it from other revisions. Review related records for any residual mentions in free text.

## Connect coding agents over SSH

The [workspace MCP configuration](../.vscode/mcp.json) registers `personal-memory` in VS Code. Configure `personal-memory-host` in your local SSH configuration with the actual hostname and username. The launcher uses that alias without forwarding any ports. To use both servers in another workspace, copy its `personal-memory` entry next to the existing `itc-memory` entry.

The remote MCP exposes `get_cli_help` from the standard `itc-memory-mcp` binary. Both binaries are installed in `~/.cargo/bin` on the deployment host.

## Backup and recovery

`scripts/personal-db.sh backup` creates a private PostgreSQL dump under `~/.config/personal-memory/backups`. Store copies securely and apply your retention policy. Record deletion does not remove older dumps. Dispose of affected backups under that policy, and reapply any subsequent deletions before returning a restored copy to service.

Use `scripts/personal-db.sh restore-test DUMP personal_restore_check` to restore to a fresh scratch database on the personal PostgreSQL instance. The command refuses to overwrite an existing database. To recover service, verify the dump in a scratch instance, stop the personal service, preserve the current cluster directory, and initialize a fresh independent cluster before restoring the verified dump into its empty `personal_memory` database as `personal_memory`. Check migration status and record counts before reconnecting clients.
