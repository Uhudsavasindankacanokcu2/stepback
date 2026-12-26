---
name: stepback-fork
description: Spawn isolated Copy-on-Write workspace forks (including ignored directories like node_modules and local SQLite databases), compare fork diffs, and safely apply winning changes back.
---

# stepback-fork

Use `stepback fork` to run parallel experiments or isolate an AI coding agent without touching your live working directory.

## Workflow

1. **Create an isolated CoW fork (includes `.env`, `node_modules`, and `.db` files):**
   ```bash
   stepback fork create refactor-a
   ```
2. **Run edits or tests inside `.stepback/forks/refactor-a`, then inspect file + SQLite deltas:**
   ```bash
   stepback fork diff refactor-a
   ```
3. **Apply changes safely (automatically takes a pre-apply safety snapshot first):**
   ```bash
   stepback fork apply refactor-a
   ```
4. **Clean up forks when finished:**
   ```bash
   stepback fork clean --all
   ```
