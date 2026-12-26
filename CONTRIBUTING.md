# Contributing to stepback

`stepback` is a zero-dependency Rust CLI, hook engine, and MCP server. Keep changes small, deterministic, and dependency-free (`Cargo.toml` must stay at `0` crates).

## Local Checks

```bash
cargo clippy --all-targets -- -D warnings
cargo test
cargo run --release -- selftest
```

Pull requests adding new filesystem backends, SQLite inspection checks, or hook rules should include a deterministic self-test case in `src/selftest.rs`.
