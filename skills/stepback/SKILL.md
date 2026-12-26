---
name: stepback
description: Take instant Copy-on-Write workspace and SQLite snapshots, roll back failed migrations or shell commands, and inspect SQLite table row-count deltas before and after risky edits.
---

# stepback

Use `stepback` before any destructive refactor, database migration, dependency upgrade, or bulk file edit.

## Workflow

1. **Snapshot before editing:**
   ```bash
   stepback snap -m "before migration" --tag pre-migrate
   ```
2. **Wrap risky commands with automatic rollback:**
   ```bash
   stepback run --rollback-on-fail -- npm run migrate
   ```
3. **Inspect file and SQLite row-count deltas:**
   ```bash
   stepback diff
   stepback sqlite data/app.db
   ```
4. **Instant undo / redo (recovers untracked files, `.env`, and SQLite `-wal`/`-shm`):**
   ```bash
   stepback undo
   stepback redo
   stepback restore pre-migrate
   ```
5. **Claude Code / Cursor / Codex PreToolUse safety hook:**
   ```bash
   stepback hook pre-tool
   ```
   Automatically snapshots the workspace before risky shell commands or file writes and blocks catastrophic commands like `rm -rf /*`.
