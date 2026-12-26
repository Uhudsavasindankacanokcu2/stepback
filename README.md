<p align="center">
  <img src="./assets/banner.svg" alt="stepback — Instant Copy-on-Write Workspace and SQLite Time Machine" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/Uhudsavasindankacanokcu2/stepback/actions/workflows/ci.yml"><img src="https://github.com/Uhudsavasindankacanokcu2/stepback/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/Uhudsavasindankacanokcu2/stepback/releases"><img src="https://img.shields.io/github/v/release/Uhudsavasindankacanokcu2/stepback" alt="Release" /></a>
  <a href="https://github.com/Uhudsavasindankacanokcu2/stepback/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License" /></a>
  <a href="https://github.com/sponsors/Uhudsavasindankacanokcu2"><img src="https://img.shields.io/badge/sponsor-GitHub%20Sponsors-ea4aaa.svg" alt="Sponsor" /></a>
</p>

`stepback` is a single-binary (~589 KB, **0 external crates**) Copy-on-Write time machine and parallel sandbox for workspaces and local SQLite databases.

`git stash` and `git checkout` cannot save you when an AI coding agent, bad migration, or shell one-liner wipes untracked files, corrupts `.env`, breaks `node_modules/`, or drops rows from a local SQLite database. `stepback` snapshots the **entire** working tree (tracked, untracked, symlinks, permissions, and SQLite `.db` + `-wal` + `-shm` triplets) using native **macOS APFS `clonefile`** and **Linux `ioctl(FICLONE)`** reflinks backed by a SHA-256 content-addressed store.

## Why `stepback`?

- **True Copy-on-Write + CAS dedup:** Uses kernel `clonefile(2)` on macOS APFS and `FICLONE` on Linux Btrfs/XFS, deduplicating unchanged blobs across snapshots with pure-Rust SHA-256.
- **SQLite-aware diffs & atomic rollbacks:** Includes a pure-Rust SQLite3 B-tree inspector (`src/sqlite_inspect.rs`, no `libsqlite3` dependency) that reads `sqlite_master` and counts rows per table so `stepback diff` flags destructive row drops (`table users: 12 -> 0 rows [DESTRUCTIVE]`) instead of saying "binary file changed."
- **Safe dirty undo & redo:** Running `stepback undo` on an unsaved workspace automatically captures an `auto:pre-undo` checkpoint first so `stepback redo` can always step back forward without losing edits.
- **Automatic rollback wrapper:** `stepback run --rollback-on-fail -- <cmd>` checkpoints first, prints file + SQLite deltas, and atomically reverts everything if `<cmd>` exits non-zero.
- **Instant isolated CoW forks:** `stepback fork create <name>` clones the entire workspace — including ignored directories (`node_modules/`, `.env`, local `.db`) — in milliseconds so parallel agents can experiment safely and merge back with `stepback fork apply <name>`.
- **Built-in AI agent hook & MCP server:** Ships with `stepback hook pre-tool` (for Claude Code, Cursor, and Codex) and `stepback mcp` (stdio JSON-RPC 2.0).

## Quick Start

```bash
# 1. Capture a baseline snapshot (tracked, untracked, .env, SQLite DBs)
stepback snap -m "before migration" --tag baseline

# 2. Wrap a risky migration or agent script with automatic rollback on failure
stepback run --rollback-on-fail -- ./scripts/migrate.sh

# 3. Inspect file and SQLite row-count deltas
stepback diff
stepback sqlite data/app.db

# 4. Step backward or forward across snapshots (or jump by tag/ID)
stepback undo
stepback redo
stepback restore baseline

# 5. Spawn an isolated CoW sandbox for a parallel agent or experiment
stepback fork create experiment-a
stepback fork diff experiment-a
stepback fork apply experiment-a
stepback fork clean --all
```

## Benchmarks

Measured on Apple M2 (macOS APFS) via `stepback bench` (500 source files + 1 SQLite3 database, 6-file + DB mutation between cold and warm runs):

| Operation | Measured Latency | Throughput / Notes |
| :--- | ---: | :--- |
| Cold `snap` (501 files) | **168.23 ms** | `2,978 files/sec` (`apfs-clonefile`, 501 new blobs) |
| Warm `snap` (6 Δ + DB) | **28.43 ms** | `17,625 files/sec` (6 new, 495 CAS-reused) |
| `undo` (6 Δ + DB) | **35.50 ms** | Restores files, modes, symlinks, and SQLite WAL |
| `fork create` (501 files) | **69.37 ms** | `7,222 files/sec` (`apfs-clonefile` isolated clone) |

## Installation

### Prebuilt Binaries

Download the latest archive for macOS (`arm64`, `amd64`) or Linux (`amd64`, `arm64`) from [GitHub Releases](https://github.com/Uhudsavasindankacanokcu2/stepback/releases) and verify against `SHA256SUMS`.

### Homebrew

```bash
brew install Uhudsavasindankacanokcu2/tap/stepback
```

### Build from Source

```bash
git clone https://github.com/Uhudsavasindankacanokcu2/stepback.git
cd stepback
make install
```

### Agent Plugin (Claude Code / Cursor / Antigravity)

`stepback` ships with `plugin.json`, `.claude-plugin/plugin.json`, `.cursor-plugin/plugin.json`, `mcp_config.json`, `rules/AGENTS.md`, and two skills (`skills/stepback/SKILL.md`, `skills/stepback-fork/SKILL.md`).

To wire `stepback` as a `PreToolUse` safety hook that automatically snapshots before risky shell commands (`rm -rf`, `git reset --hard`, `DROP TABLE`, `sed -i`, etc.) and blocks catastrophic patterns like `rm -rf /*`:

```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash|Write|Edit",
        "hooks": [
          { "type": "command", "command": "stepback hook pre-tool" }
        ]
      }
    ]
  }
}
```

## CLI Reference

| Command | Description |
| :--- | :--- |
| `stepback init` | Initialize `.stepback` store |
| `stepback snap [-m MSG] [--tag TAG]` | Capture a CoW + CAS workspace & SQLite snapshot |
| `stepback undo [--steps N] [--dry-run]` | Roll back workspace and SQLite DBs to `HEAD - N` |
| `stepback redo [--steps N] [--dry-run]` | Step forward on the snapshot timeline |
| `stepback restore <ID\|TAG> [--dry-run]` | Jump directly to a snapshot ID or tag |
| `stepback run [--rollback-on-fail] [-m LABEL] -- <CMD...>` | Snapshot before running `<CMD>`, show deltas, rollback on non-zero exit |
| `stepback status` | Show `HEAD`, timeline depth, redo count, and live deltas |
| `stepback diff [FROM] [TO]` | Show file and SQLite table row-count deltas |
| `stepback log` | Print snapshot timeline |
| `stepback gc [--keep N]` | Keep last `N` snapshots and sweep unreferenced blobs |
| `stepback fork create\|list\|diff\|apply\|clean` | Manage isolated CoW workspace forks |
| `stepback sqlite <FILE>` | Inspect SQLite3 tables and row counts in pure Rust |
| `stepback hook pre-tool [--no-block]` | Run `PreToolUse` auto-snapshot & catastrophic command guard |
| `stepback mcp` | Start stdio JSON-RPC 2.0 MCP server |
| `stepback selftest` | Run 16 built-in end-to-end verification tests |
| `stepback bench` | Run 500-file + SQLite benchmark |

Global flags: `-C` / `--dir <path>`, `--store <path>`, `--include-git`, `--json`, `-h` / `--help`, `-V` / `--version`.

## Verification

```bash
cargo clippy --all-targets -- -D warnings
cargo test
stepback selftest
```

## License

MIT — see [LICENSE](./LICENSE).
