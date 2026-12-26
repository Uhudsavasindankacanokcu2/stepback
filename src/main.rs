use std::env;
use std::path::{Path, PathBuf};
use std::process;

use stepback::engine::Store;
use stepback::fork::{fork_apply, fork_clean, fork_create, fork_diff, fork_list};
use stepback::hook::run_pre_tool_hook;
use stepback::json::escape_json;
use stepback::mcp::serve_stdio;
use stepback::selftest::{run_bench, run_selftest};
use stepback::sqlite_inspect::inspect_sqlite;

const VERSION: &str = "1.1.0";

fn print_help() {
    println!(
        "stepback {VERSION} — Instant Copy-on-Write workspace & SQLite time machine

USAGE:
  stepback [GLOBAL FLAGS] <COMMAND> [ARGS]

GLOBAL FLAGS:
  -C, --dir <path>      Target workspace directory (default: current directory)
  --store <path>        External snapshot store directory (default: <dir>/.stepback)
  --include-git         Include .git directory in snapshots and forks
  --json                Machine-readable JSON output
  -h, --help            Print help
  -V, --version         Print version

COMMANDS:
  init                  Initialize .stepback store in the workspace
  snap [-m MSG] [--tag TAG]
                        Capture an instant CoW + CAS snapshot (including untracked files & SQLite DBs)
  undo [--steps N] [--dry-run]
                        Restore workspace and SQLite (-wal/-shm) to HEAD - N (auto-saves dirty state)
  redo [--steps N] [--dry-run]
                        Step forward along the snapshot timeline
  restore <ID|TAG> [--dry-run]
                        Jump directly to a specific snapshot ID or tag
  run [--rollback-on-fail] [-m LABEL] -- <CMD...>
                        Snapshot before running CMD, report file + SQLite deltas, rollback on failure
  status                Show HEAD snapshot, dirty file count, and SQLite deltas
  diff [FROM] [TO]      Show file and SQLite table/row-count deltas (default: HEAD -> live)
  log                   List snapshot timeline with tags, sizes, strategies, and SQLite counts
  gc [--keep N]         Keep last N snapshots and prune unreferenced CAS blobs (default: 20)
  fork create <NAME> [--out <DIR>]
                        Clone entire workspace (incl. node_modules, .env, SQLite) via native CoW
  fork list             List active workspace forks
  fork diff <NAME>      Show file + SQLite deltas between live workspace and fork
  fork apply <NAME>     Snapshot live workspace and apply changes from fork
  fork clean [NAME|--all]
                        Remove one or all forks
  sqlite <FILE>         Inspect a SQLite3 database's tables and row counts in pure Rust
  hook pre-tool [--no-block]
                        Claude Code / Cursor / Codex PreToolUse hook (auto-snap + catastrophic block)
  mcp                   Run stdio JSON-RPC 2.0 MCP server for AI coding agents
  selftest              Run built-in 16-test verification suite
  bench                 Run 500-file + SQLite CoW benchmark"
    );
}

fn main() {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    if raw_args.is_empty() {
        print_help();
        return;
    }

    let mut dir = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut custom_store: Option<PathBuf> = None;
    let mut include_git = false;
    let mut json_out = false;
    let mut rest: Vec<String> = Vec::new();

    let mut i = 0;
    let mut seen_cmd = false;
    while i < raw_args.len() {
        let a = &raw_args[i];
        if !seen_cmd {
            match a.as_str() {
                "-h" | "--help" => {
                    print_help();
                    return;
                }
                "-V" | "--version" => {
                    println!("stepback {}", VERSION);
                    return;
                }
                "-C" | "--dir" => {
                    if i + 1 >= raw_args.len() {
                        eprintln!("error: --dir requires a path");
                        process::exit(2);
                    }
                    dir = PathBuf::from(&raw_args[i + 1]);
                    i += 2;
                    continue;
                }
                "--store" => {
                    if i + 1 >= raw_args.len() {
                        eprintln!("error: --store requires a path");
                        process::exit(2);
                    }
                    custom_store = Some(PathBuf::from(&raw_args[i + 1]));
                    i += 2;
                    continue;
                }
                "--include-git" => {
                    include_git = true;
                    i += 1;
                    continue;
                }
                "--json" => {
                    json_out = true;
                    i += 1;
                    continue;
                }
                _ => {
                    seen_cmd = true;
                }
            }
        }
        rest.push(a.clone());
        i += 1;
    }

    if rest.is_empty() {
        print_help();
        return;
    }

    let cmd = rest[0].as_str();
    let args = &rest[1..];
    if args.iter().any(|x| x == "-h" || x == "--help") && cmd != "run" {
        print_help();
        return;
    }

    let code = match cmd {
        "init" => cmd_init(&dir, custom_store.as_deref(), include_git, json_out),
        "snap" => cmd_snap(&dir, custom_store.as_deref(), include_git, json_out, args),
        "undo" => cmd_undo(&dir, custom_store.as_deref(), include_git, json_out, args),
        "redo" => cmd_redo(&dir, custom_store.as_deref(), include_git, json_out, args),
        "restore" => cmd_restore(&dir, custom_store.as_deref(), include_git, json_out, args),
        "run" => cmd_run(&dir, custom_store.as_deref(), include_git, json_out, args),
        "status" => cmd_status(&dir, custom_store.as_deref(), include_git, json_out),
        "diff" => cmd_diff(&dir, custom_store.as_deref(), include_git, json_out, args),
        "log" => cmd_log(&dir, custom_store.as_deref(), include_git, json_out),
        "gc" => cmd_gc(&dir, custom_store.as_deref(), include_git, json_out, args),
        "fork" => cmd_fork(&dir, custom_store.as_deref(), include_git, json_out, args),
        "sqlite" => cmd_sqlite(json_out, args),
        "hook" => cmd_hook(&dir, args),
        "mcp" => match serve_stdio(&dir) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("mcp error: {}", e);
                1
            }
        },
        "selftest" => {
            println!("Running stepback {} self-tests...", VERSION);
            match run_selftest() {
                Ok(n) => {
                    println!("All {}/{} self-tests passed.", n, n);
                    0
                }
                Err(e) => {
                    eprintln!("{}", e);
                    1
                }
            }
        }
        "bench" => match run_bench() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("bench error: {}", e);
                1
            }
        },
        other => {
            eprintln!("unknown command: {} (run `stepback --help`)", other);
            2
        }
    };
    process::exit(code);
}

fn open_store(dir: &Path, store: Option<&Path>, include_git: bool) -> Store {
    match Store::open(dir, store, include_git) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error opening workspace {}: {}", dir.display(), e);
            process::exit(1);
        }
    }
}

fn cmd_init(dir: &Path, custom: Option<&Path>, include_git: bool, json_out: bool) -> i32 {
    let store = open_store(dir, custom, include_git);
    if let Err(e) = store.init() {
        eprintln!("init error: {}", e);
        return 1;
    }
    if json_out {
        println!(
            "{{\"ok\":true,\"store\":{}}}",
            escape_json(&store.store_dir.display().to_string())
        );
    } else {
        println!(
            "Initialized stepback store at {}",
            store.store_dir.display()
        );
    }
    0
}

fn cmd_snap(
    dir: &Path,
    custom: Option<&Path>,
    include_git: bool,
    json_out: bool,
    args: &[String],
) -> i32 {
    let mut message = String::from("manual snapshot");
    let mut tag: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-m" | "--message" if i + 1 < args.len() => {
                message = args[i + 1].clone();
                i += 2;
            }
            "--tag" if i + 1 < args.len() => {
                tag = Some(args[i + 1].clone());
                i += 2;
            }
            _ => i += 1,
        }
    }
    let store = open_store(dir, custom, include_git);
    match store.snap(&message, tag.as_deref()) {
        Ok(m) => {
            if json_out {
                println!(
                    "{{\"id\":{},\"timestamp\":{},\"files\":{},\"bytes\":{},\"new_blobs\":{},\"reused_blobs\":{},\"sqlite_files\":{},\"strategy\":{},\"tag\":{},\"message\":{}}}",
                    m.id,
                    m.timestamp,
                    m.file_count,
                    m.total_bytes,
                    m.new_blobs,
                    m.reused_blobs,
                    m.sqlite_files,
                    escape_json(&m.strategy),
                    escape_json(&m.tag),
                    escape_json(&m.message)
                );
            } else {
                let tag_s = if m.tag.is_empty() {
                    String::new()
                } else {
                    format!(" [tag: {}]", m.tag)
                };
                println!(
                    "Snapshot #{}{} — {} files ({} bytes, {} new / {} reused blobs, {} sqlite DBs, {}) — {}",
                    m.id,
                    tag_s,
                    m.file_count,
                    m.total_bytes,
                    m.new_blobs,
                    m.reused_blobs,
                    m.sqlite_files,
                    m.strategy,
                    m.message
                );
            }
            0
        }
        Err(e) => {
            eprintln!("snap error: {}", e);
            1
        }
    }
}

fn parse_steps_and_dry(args: &[String]) -> (usize, bool) {
    let mut steps = 1usize;
    let mut dry = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--steps" | "-n" if i + 1 < args.len() => {
                steps = args[i + 1].parse().unwrap_or(1).max(1);
                i += 2;
            }
            "--dry-run" => {
                dry = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    (steps, dry)
}

fn cmd_undo(
    dir: &Path,
    custom: Option<&Path>,
    include_git: bool,
    json_out: bool,
    args: &[String],
) -> i32 {
    let (steps, dry) = parse_steps_and_dry(args);
    let store = open_store(dir, custom, include_git);
    match store.undo(steps, dry) {
        Ok((id, diff)) => {
            if json_out {
                println!(
                    "{{\"restored_id\":{},\"dry_run\":{},\"diff\":{}}}",
                    id,
                    dry,
                    diff.to_json()
                );
            } else {
                let verb = if dry { "Would restore" } else { "Restored" };
                println!("{} snapshot #{}", verb, id);
                println!("{}", diff.format_human());
            }
            0
        }
        Err(e) => {
            eprintln!("undo error: {}", e);
            1
        }
    }
}

fn cmd_redo(
    dir: &Path,
    custom: Option<&Path>,
    include_git: bool,
    json_out: bool,
    args: &[String],
) -> i32 {
    let (steps, dry) = parse_steps_and_dry(args);
    let store = open_store(dir, custom, include_git);
    match store.redo(steps, dry) {
        Ok((id, diff)) => {
            if json_out {
                println!(
                    "{{\"restored_id\":{},\"dry_run\":{},\"diff\":{}}}",
                    id,
                    dry,
                    diff.to_json()
                );
            } else {
                let verb = if dry { "Would redo to" } else { "Redid to" };
                println!("{} snapshot #{}", verb, id);
                println!("{}", diff.format_human());
            }
            0
        }
        Err(e) => {
            eprintln!("redo error: {}", e);
            1
        }
    }
}

fn cmd_restore(
    dir: &Path,
    custom: Option<&Path>,
    include_git: bool,
    json_out: bool,
    args: &[String],
) -> i32 {
    let mut target = None;
    let mut dry = false;
    for a in args {
        if a == "--dry-run" {
            dry = true;
        } else if target.is_none() {
            target = Some(a.clone());
        }
    }
    let Some(spec) = target else {
        eprintln!("usage: stepback restore <ID|TAG> [--dry-run]");
        return 2;
    };
    let store = open_store(dir, custom, include_git);
    match store.restore_ref(&spec, dry) {
        Ok((id, diff)) => {
            if json_out {
                println!(
                    "{{\"restored_id\":{},\"dry_run\":{},\"diff\":{}}}",
                    id,
                    dry,
                    diff.to_json()
                );
            } else {
                println!("Restored snapshot #{}", id);
                println!("{}", diff.format_human());
            }
            0
        }
        Err(e) => {
            eprintln!("restore error: {}", e);
            1
        }
    }
}

fn cmd_run(
    dir: &Path,
    custom: Option<&Path>,
    include_git: bool,
    json_out: bool,
    args: &[String],
) -> i32 {
    let mut rollback = false;
    let mut label: Option<String> = None;
    let mut cmd_vec: Vec<String> = Vec::new();
    let mut i = 0;
    let mut in_cmd = false;
    while i < args.len() {
        if in_cmd {
            cmd_vec.push(args[i].clone());
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--" => {
                in_cmd = true;
                i += 1;
            }
            "--rollback-on-fail" => {
                rollback = true;
                i += 1;
            }
            "-m" | "--message" if i + 1 < args.len() => {
                label = Some(args[i + 1].clone());
                i += 2;
            }
            _ => {
                in_cmd = true;
                cmd_vec.push(args[i].clone());
                i += 1;
            }
        }
    }
    if cmd_vec.is_empty() {
        eprintln!("usage: stepback run [--rollback-on-fail] -- <command...>");
        return 2;
    }
    let store = open_store(dir, custom, include_git);
    match store.run_command(&cmd_vec, rollback, label.as_deref()) {
        Ok((exit_code, snap_id, diff, rolled_back)) => {
            if json_out {
                println!(
                    "{{\"exit_code\":{},\"pre_snapshot_id\":{},\"rolled_back\":{},\"diff\":{}}}",
                    exit_code,
                    snap_id,
                    rolled_back,
                    diff.to_json()
                );
            } else {
                if rolled_back {
                    eprintln!(
                        "stepback: command exited {} — rolled back workspace to snapshot #{}",
                        exit_code, snap_id
                    );
                } else {
                    println!(
                        "stepback: command exited {} (pre-snapshot #{})",
                        exit_code, snap_id
                    );
                }
                if !diff.is_empty() {
                    println!("{}", diff.format_human());
                }
            }
            exit_code
        }
        Err(e) => {
            eprintln!("run error: {}", e);
            1
        }
    }
}

fn cmd_status(dir: &Path, custom: Option<&Path>, include_git: bool, json_out: bool) -> i32 {
    let store = open_store(dir, custom, include_git);
    let Ok(st) = store.load_state() else {
        eprintln!("failed to load state");
        return 1;
    };
    let head_id = st.head_index.and_then(|idx| st.timeline.get(idx).copied());
    let Some(hid) = head_id else {
        if json_out {
            println!("{{\"head\":null,\"snapshots\":0}}");
        } else {
            println!("No snapshots yet. Run `stepback snap -m \"initial\"` to capture one.");
        }
        return 0;
    };
    let Ok(snap) = store.load_snapshot(hid) else {
        eprintln!("failed to load HEAD snapshot #{}", hid);
        return 1;
    };
    let Ok(live) = store.scan_live_entries() else {
        eprintln!("failed to scan workspace");
        return 1;
    };
    let diff = Store::diff_entries(&snap.entries, &live);
    let redo_avail = st
        .timeline
        .len()
        .saturating_sub(st.head_index.unwrap_or(0) + 1);
    if json_out {
        println!(
            "{{\"head\":{},\"snapshots\":{},\"redo_available\":{},\"dirty\":{},\"diff\":{}}}",
            hid,
            st.timeline.len(),
            redo_avail,
            !diff.is_empty(),
            diff.to_json()
        );
    } else {
        println!(
            "HEAD: #{} ({}) | timeline: {} snapshots | redo available: {}",
            hid,
            snap.meta.message,
            st.timeline.len(),
            redo_avail
        );
        println!("{}", diff.format_human());
    }
    0
}

fn cmd_diff(
    dir: &Path,
    custom: Option<&Path>,
    include_git: bool,
    json_out: bool,
    args: &[String],
) -> i32 {
    let store = open_store(dir, custom, include_git);
    let from_spec = args.first().map(|s| s.as_str()).unwrap_or("HEAD");
    let from_id = match store.resolve_ref(from_spec) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("diff error: {}", e);
            return 1;
        }
    };
    let Ok(from_snap) = store.load_snapshot(from_id) else {
        eprintln!("failed to load snapshot #{}", from_id);
        return 1;
    };
    let to_entries = if let Some(to_spec) = args.get(1) {
        match store
            .resolve_ref(to_spec)
            .and_then(|id| store.load_snapshot(id))
        {
            Ok(s) => s.entries,
            Err(e) => {
                eprintln!("diff error: {}", e);
                return 1;
            }
        }
    } else {
        match store.scan_live_entries() {
            Ok(e) => e,
            Err(e) => {
                eprintln!("scan error: {}", e);
                return 1;
            }
        }
    };
    let diff = Store::diff_entries(&from_snap.entries, &to_entries);
    if json_out {
        println!("{}", diff.to_json());
    } else {
        println!("{}", diff.format_human());
    }
    0
}

fn cmd_log(dir: &Path, custom: Option<&Path>, include_git: bool, json_out: bool) -> i32 {
    let store = open_store(dir, custom, include_git);
    match store.list_history() {
        Ok((head_id, metas)) => {
            if json_out {
                let items: Vec<String> = metas
                    .iter()
                    .map(|m| {
                        format!(
                            "{{\"id\":{},\"is_head\":{},\"timestamp\":{},\"files\":{},\"sqlite_files\":{},\"strategy\":{},\"tag\":{},\"message\":{}}}",
                            m.id,
                            head_id == Some(m.id),
                            m.timestamp,
                            m.file_count,
                            m.sqlite_files,
                            escape_json(&m.strategy),
                            escape_json(&m.tag),
                            escape_json(&m.message)
                        )
                    })
                    .collect();
                println!("[{}]", items.join(","));
            } else if metas.is_empty() {
                println!("No snapshots in timeline.");
            } else {
                for m in metas.iter().rev() {
                    let marker = if head_id == Some(m.id) { "* " } else { "  " };
                    let tag = if m.tag.is_empty() {
                        String::new()
                    } else {
                        format!(" [{}]", m.tag)
                    };
                    println!(
                        "{}#{:<4}{} {} files  {} sqlite  ({:<14})  {}",
                        marker, m.id, tag, m.file_count, m.sqlite_files, m.strategy, m.message
                    );
                }
            }
            0
        }
        Err(e) => {
            eprintln!("log error: {}", e);
            1
        }
    }
}

fn cmd_gc(
    dir: &Path,
    custom: Option<&Path>,
    include_git: bool,
    json_out: bool,
    args: &[String],
) -> i32 {
    let mut keep = 20usize;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--keep" && i + 1 < args.len() {
            keep = args[i + 1].parse().unwrap_or(20);
            i += 2;
        } else {
            i += 1;
        }
    }
    let store = open_store(dir, custom, include_git);
    match store.gc(keep) {
        Ok((snaps, blobs)) => {
            if json_out {
                println!(
                    "{{\"removed_snapshots\":{},\"removed_blobs\":{}}}",
                    snaps, blobs
                );
            } else {
                println!(
                    "GC complete: removed {} snapshot(s) and {} unreferenced blob(s).",
                    snaps, blobs
                );
            }
            0
        }
        Err(e) => {
            eprintln!("gc error: {}", e);
            1
        }
    }
}

fn cmd_fork(
    dir: &Path,
    custom: Option<&Path>,
    include_git: bool,
    json_out: bool,
    args: &[String],
) -> i32 {
    let Some(sub) = args.first().map(|s| s.as_str()) else {
        eprintln!("usage: stepback fork <create|list|diff|apply|clean> ...");
        return 2;
    };
    let store = open_store(dir, custom, include_git);
    match sub {
        "create" => {
            let Some(name) = args.get(1) else {
                eprintln!("usage: stepback fork create <name> [--out <dir>]");
                return 2;
            };
            let mut out_dir: Option<PathBuf> = None;
            let mut i = 2;
            while i < args.len() {
                if args[i] == "--out" && i + 1 < args.len() {
                    out_dir = Some(PathBuf::from(&args[i + 1]));
                    i += 2;
                } else {
                    i += 1;
                }
            }
            match fork_create(&store, name, out_dir.as_deref()) {
                Ok(info) => {
                    if json_out {
                        println!(
                            "{{\"name\":{},\"path\":{},\"files\":{},\"strategy\":{}}}",
                            escape_json(&info.name),
                            escape_json(&info.path.display().to_string()),
                            info.files_cloned,
                            escape_json(&info.strategy)
                        );
                    } else {
                        println!(
                            "Created CoW fork '{}' at {} ({} items, {})",
                            info.name,
                            info.path.display(),
                            info.files_cloned,
                            info.strategy
                        );
                    }
                    0
                }
                Err(e) => {
                    eprintln!("fork create error: {}", e);
                    1
                }
            }
        }
        "list" => match fork_list(&store) {
            Ok(list) => {
                if json_out {
                    let items: Vec<String> = list
                        .iter()
                        .map(|(n, p)| {
                            format!(
                                "{{\"name\":{},\"path\":{}}}",
                                escape_json(n),
                                escape_json(&p.display().to_string())
                            )
                        })
                        .collect();
                    println!("[{}]", items.join(","));
                } else if list.is_empty() {
                    println!("No active forks.");
                } else {
                    for (n, p) in list {
                        println!("  {:<20} {}", n, p.display());
                    }
                }
                0
            }
            Err(e) => {
                eprintln!("fork list error: {}", e);
                1
            }
        },
        "diff" => {
            let Some(name) = args.get(1) else {
                eprintln!("usage: stepback fork diff <name>");
                return 2;
            };
            match fork_diff(&store, name) {
                Ok(diff) => {
                    if json_out {
                        println!("{}", diff.to_json());
                    } else {
                        println!("{}", diff.format_human());
                    }
                    0
                }
                Err(e) => {
                    eprintln!("fork diff error: {}", e);
                    1
                }
            }
        }
        "apply" => {
            let Some(name) = args.get(1) else {
                eprintln!("usage: stepback fork apply <name>");
                return 2;
            };
            match fork_apply(&store, name) {
                Ok((pre_id, diff)) => {
                    if json_out {
                        println!(
                            "{{\"applied\":{},\"pre_snapshot_id\":{},\"diff\":{}}}",
                            escape_json(name),
                            pre_id,
                            diff.to_json()
                        );
                    } else {
                        println!(
                            "Applied fork '{}' (pre-apply safety snapshot #{})",
                            name, pre_id
                        );
                        println!("{}", diff.format_human());
                    }
                    0
                }
                Err(e) => {
                    eprintln!("fork apply error: {}", e);
                    1
                }
            }
        }
        "clean" => {
            let name = match args.get(1).map(|s| s.as_str()) {
                None | Some("--all") => None,
                Some(n) => Some(n),
            };
            match fork_clean(&store, name) {
                Ok(n) => {
                    if json_out {
                        println!("{{\"removed\":{}}}", n);
                    } else {
                        println!("Removed {} fork(s).", n);
                    }
                    0
                }
                Err(e) => {
                    eprintln!("fork clean error: {}", e);
                    1
                }
            }
        }
        other => {
            eprintln!("unknown fork subcommand: {}", other);
            2
        }
    }
}

fn cmd_sqlite(json_out: bool, args: &[String]) -> i32 {
    let Some(file) = args.first() else {
        eprintln!("usage: stepback sqlite <database.db>");
        return 2;
    };
    match inspect_sqlite(std::path::Path::new(file)) {
        Some(s) => {
            if json_out {
                let tables: Vec<String> = s
                    .tables
                    .iter()
                    .map(|(k, v)| format!("{}:{}", escape_json(k), v))
                    .collect();
                println!(
                    "{{\"page_size\":{},\"page_count\":{},\"change_counter\":{},\"schema_cookie\":{},\"journal_mode\":{},\"tables\":{{{}}}}}",
                    s.page_size,
                    s.page_count,
                    s.change_counter,
                    s.schema_cookie,
                    escape_json(&s.journal_mode),
                    tables.join(",")
                );
            } else {
                println!(
                    "{}: page_size={} pages={} change_counter={} journal={}",
                    file, s.page_size, s.page_count, s.change_counter, s.journal_mode
                );
                for (t, r) in &s.tables {
                    println!("  table {:<24} {} rows", t, r);
                }
            }
            0
        }
        None => {
            eprintln!("not a valid SQLite3 database: {}", file);
            1
        }
    }
}

fn cmd_hook(dir: &Path, args: &[String]) -> i32 {
    if args.first().map(|s| s.as_str()) != Some("pre-tool") {
        eprintln!("usage: stepback hook pre-tool [--no-block]");
        return 2;
    }
    let block = !args.iter().any(|a| a == "--no-block");
    match run_pre_tool_hook(dir, block) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("hook error: {}", e);
            1
        }
    }
}
