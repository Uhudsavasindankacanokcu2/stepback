# Changelog

## v1.1.0 - 2026-12-27

- Added `.stepbackignore` support in `src/engine.rs` (directory prefixes like `target/`, wildcards `*.log`, comments `#`, and `!` negation overrides) (Closes #1).
- Extended `src/sqlite_inspect.rs` with a pure-Rust SQLite WAL (`-wal`) frame overlay (`0x377f0682` / `0x377f0683`) so `stepback sqlite` and `stepback diff` report live uncheckpointed WAL row counts (Closes #2).
- Expanded built-in self-tests to 18 (`18/18` passing).

## v1.0.0 — 2026-12-27

- Initial zero-dependency Rust release (`0` external crates).
- Native macOS APFS `clonefile(2)` and Linux `ioctl(FICLONE)` Copy-on-Write snapshots backed by a pure-Rust SHA-256 content-addressed store.
- Pure-Rust SQLite3 B-tree inspector (`src/sqlite_inspect.rs`) with table row-count deltas and atomic `.db`/`-wal`/`-shm` rollback.
- `snap`, `undo`, `redo`, `restore`, `run --rollback-on-fail`, `status`, `diff`, `log`, `gc`, and `sqlite` commands.
- Parallel CoW workspace sandboxes (`fork create|list|diff|apply|clean`) preserving untracked files, `.env`, `node_modules/`, and local SQLite databases.
- Claude Code / Cursor / Codex `PreToolUse` safety hook (`hook pre-tool`) and stdio JSON-RPC 2.0 MCP server (`mcp`).
- 16 built-in end-to-end self-tests (`selftest`) and 500-file + SQLite benchmark (`bench`).
