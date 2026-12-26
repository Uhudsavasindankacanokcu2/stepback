# stepback agent safety workflow

Before executing destructive shell commands, database migrations, or multi-file refactors:

1. **Checkpoint first:** run `stepback snap -m "pre-edit"` (or MCP tool `stepback_snap`) to capture tracked files, untracked files, `.env`, and SQLite `.db`/`-wal`/`-shm` state via Copy-on-Write.
2. **Guard risky commands:** wrap migrations and bulk scripts in `stepback run --rollback-on-fail -- <cmd>` so any non-zero exit atomically restores files and SQLite databases.
3. **Isolate big experiments:** use `stepback fork create <name>` (or `stepback_fork_create`) to test changes inside a zero-copy clone that preserves `node_modules/` and local DBs, inspect `stepback fork diff <name>`, and apply with `stepback fork apply <name>`.
4. **Recover instantly:** run `stepback undo` (or `stepback_undo`) if an edit breaks the workspace or drops SQLite rows.
