use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::cow::sha256_bytes;
use crate::engine::Store;
use crate::fork::{fork_apply, fork_clean, fork_create, fork_diff, fork_list};
use crate::hook::{evaluate_hook_payload, HookAction};
use crate::mcp::handle_mcp_request;
use crate::sqlite_inspect::{build_synthetic_sqlite, diff_sqlite, inspect_sqlite_bytes};

struct TempWorkspace {
    path: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("stepback-test-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp workspace");
        Self { path: dir }
    }
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

type TestFn = fn() -> Result<(), String>;

pub fn run_selftest() -> Result<usize, String> {
    let tests: &[(&str, TestFn)] = &[
        ("t01_sha256_rfc_vector", t01_sha256_rfc_vector),
        ("t02_snap_and_dedup", t02_snap_and_dedup),
        ("t03_undo_and_redo_cycle", t03_undo_and_redo_cycle),
        (
            "t04_dirty_workspace_auto_pre_undo",
            t04_dirty_workspace_auto_pre_undo,
        ),
        ("t05_restore_by_tag_and_id", t05_restore_by_tag_and_id),
        (
            "t06_delete_and_orphan_dir_cleanup",
            t06_delete_and_orphan_dir_cleanup,
        ),
        ("t07_permissions_and_symlinks", t07_permissions_and_symlinks),
        ("t08_run_rollback_on_fail", t08_run_rollback_on_fail),
        ("t09_run_keep_on_success", t09_run_keep_on_success),
        (
            "t10_sqlite_btree_parser_and_delta",
            t10_sqlite_btree_parser_and_delta,
        ),
        (
            "t11_sqlite_wal_atomic_rollback",
            t11_sqlite_wal_atomic_rollback,
        ),
        (
            "t12_fork_create_diff_apply_clean",
            t12_fork_create_diff_apply_clean,
        ),
        ("t13_hook_pre_tool_snapshot", t13_hook_pre_tool_snapshot),
        ("t14_hook_blocks_catastrophic", t14_hook_blocks_catastrophic),
        ("t15_mcp_jsonrpc_roundtrip", t15_mcp_jsonrpc_roundtrip),
        (
            "t16_gc_reclaims_unreferenced_blobs",
            t16_gc_reclaims_unreferenced_blobs,
        ),
        (
            "t17_stepbackignore_globs_and_negation",
            t17_stepbackignore_globs_and_negation,
        ),
        (
            "t18_sqlite_wal_live_frame_overlay",
            t18_sqlite_wal_live_frame_overlay,
        ),
    ];

    for (name, func) in tests {
        func().map_err(|e| format!("FAIL {}: {}", name, e))?;
        println!("  PASS {}", name);
    }
    Ok(tests.len())
}

fn t01_sha256_rfc_vector() -> Result<(), String> {
    let got = sha256_bytes(b"abc");
    let want = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    if got != want {
        return Err(format!("sha256 mismatch: {} != {}", got, want));
    }
    Ok(())
}

fn t02_snap_and_dedup() -> Result<(), String> {
    let ws = TempWorkspace::new("t02");
    fs::write(ws.path().join("a.txt"), "hello world\n").map_err(|e| e.to_string())?;
    fs::write(ws.path().join("b.txt"), "hello world\n").map_err(|e| e.to_string())?;
    let store = Store::open(ws.path(), None, false).map_err(|e| e.to_string())?;
    let m1 = store
        .snap("initial", Some("v0"))
        .map_err(|e| e.to_string())?;
    if m1.new_blobs != 1 || m1.reused_blobs != 1 {
        return Err(format!(
            "expected 1 new + 1 reused, got {} + {}",
            m1.new_blobs, m1.reused_blobs
        ));
    }
    let m2 = store.snap("second", None).map_err(|e| e.to_string())?;
    if m2.new_blobs != 0 || m2.reused_blobs != 2 {
        return Err(format!(
            "expected 0 new + 2 reused, got {} + {}",
            m2.new_blobs, m2.reused_blobs
        ));
    }
    Ok(())
}

fn t03_undo_and_redo_cycle() -> Result<(), String> {
    let ws = TempWorkspace::new("t03");
    let f = ws.path().join("app.txt");
    fs::write(&f, "v1").map_err(|e| e.to_string())?;
    let store = Store::open(ws.path(), None, false).map_err(|e| e.to_string())?;
    store.snap("s1", None).map_err(|e| e.to_string())?;
    fs::write(&f, "v2").map_err(|e| e.to_string())?;
    store.snap("s2", None).map_err(|e| e.to_string())?;

    let (id, _) = store.undo(1, false).map_err(|e| e.to_string())?;
    if id != 1 || fs::read_to_string(&f).unwrap() != "v1" {
        return Err("undo did not restore v1".into());
    }
    let (id2, _) = store.redo(1, false).map_err(|e| e.to_string())?;
    if id2 != 2 || fs::read_to_string(&f).unwrap() != "v2" {
        return Err("redo did not restore v2".into());
    }
    Ok(())
}

fn t04_dirty_workspace_auto_pre_undo() -> Result<(), String> {
    let ws = TempWorkspace::new("t04");
    let f = ws.path().join("note.txt");
    fs::write(&f, "clean").map_err(|e| e.to_string())?;
    let store = Store::open(ws.path(), None, false).map_err(|e| e.to_string())?;
    store.snap("clean", None).map_err(|e| e.to_string())?;

    // Mutate without snapping, then undo should auto-capture pre-undo so redo brings it back
    fs::write(&f, "unsaved-edit").map_err(|e| e.to_string())?;
    store.undo(1, false).map_err(|e| e.to_string())?;
    if fs::read_to_string(&f).unwrap() != "clean" {
        return Err("dirty undo did not restore clean".into());
    }
    store.redo(1, false).map_err(|e| e.to_string())?;
    if fs::read_to_string(&f).unwrap() != "unsaved-edit" {
        return Err("redo after auto:pre-undo did not recover unsaved-edit".into());
    }
    Ok(())
}

fn t05_restore_by_tag_and_id() -> Result<(), String> {
    let ws = TempWorkspace::new("t05");
    let f = ws.path().join("cfg.env");
    fs::write(&f, "MODE=dev").map_err(|e| e.to_string())?;
    let store = Store::open(ws.path(), None, false).map_err(|e| e.to_string())?;
    store
        .snap("baseline", Some("golden"))
        .map_err(|e| e.to_string())?;
    fs::write(&f, "MODE=broken").map_err(|e| e.to_string())?;
    store.snap("broken", None).map_err(|e| e.to_string())?;

    store
        .restore_ref("golden", false)
        .map_err(|e| e.to_string())?;
    if fs::read_to_string(&f).unwrap() != "MODE=dev" {
        return Err("tag restore failed".into());
    }
    store.restore_ref("2", false).map_err(|e| e.to_string())?;
    if fs::read_to_string(&f).unwrap() != "MODE=broken" {
        return Err("id restore failed".into());
    }
    Ok(())
}

fn t06_delete_and_orphan_dir_cleanup() -> Result<(), String> {
    let ws = TempWorkspace::new("t06");
    fs::write(ws.path().join("keep.txt"), "ok").map_err(|e| e.to_string())?;
    let store = Store::open(ws.path(), None, false).map_err(|e| e.to_string())?;
    store.snap("base", None).map_err(|e| e.to_string())?;

    let extra_dir = ws.path().join("generated/nested");
    fs::create_dir_all(&extra_dir).map_err(|e| e.to_string())?;
    fs::write(extra_dir.join("junk.bin"), "junk").map_err(|e| e.to_string())?;
    store.undo(1, false).map_err(|e| e.to_string())?;

    if ws.path().join("generated").exists() {
        return Err("orphan directory was not cleaned up on undo".into());
    }
    Ok(())
}

fn t07_permissions_and_symlinks() -> Result<(), String> {
    let ws = TempWorkspace::new("t07");
    let script = ws.path().join("run.sh");
    fs::write(&script, "#!/bin/sh\necho hi\n").map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
        std::os::unix::fs::symlink("run.sh", ws.path().join("latest.sh"))
            .map_err(|e| e.to_string())?;
    }
    let store = Store::open(ws.path(), None, false).map_err(|e| e.to_string())?;
    store.snap("perms", None).map_err(|e| e.to_string())?;

    let _ = fs::remove_file(&script);
    let _ = fs::remove_file(ws.path().join("latest.sh"));
    store.undo(1, false).map_err(|e| e.to_string())?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&script)
            .map_err(|e| e.to_string())?
            .permissions()
            .mode()
            & 0o777;
        if mode != 0o755 {
            return Err(format!("expected 0755, got {:o}", mode));
        }
        let target = fs::read_link(ws.path().join("latest.sh")).map_err(|e| e.to_string())?;
        if target.to_string_lossy() != "run.sh" {
            return Err("symlink target not preserved".into());
        }
    }
    Ok(())
}

fn t08_run_rollback_on_fail() -> Result<(), String> {
    let ws = TempWorkspace::new("t08");
    let f = ws.path().join("important.txt");
    fs::write(&f, "safe-value").map_err(|e| e.to_string())?;
    let store = Store::open(ws.path(), None, false).map_err(|e| e.to_string())?;

    let cmd = vec![
        "sh".to_string(),
        "-c".to_string(),
        "echo corrupted > important.txt && exit 42".to_string(),
    ];
    let (code, _, diff, rolled_back) = store
        .run_command(&cmd, true, Some("risky-cmd"))
        .map_err(|e| e.to_string())?;
    if code != 42 || !rolled_back || diff.modified.is_empty() {
        return Err(format!(
            "expected exit 42 + rollback, got code={} rb={}",
            code, rolled_back
        ));
    }
    if fs::read_to_string(&f).unwrap() != "safe-value" {
        return Err("file was not rolled back on failure".into());
    }
    Ok(())
}

fn t09_run_keep_on_success() -> Result<(), String> {
    let ws = TempWorkspace::new("t09");
    let f = ws.path().join("out.txt");
    fs::write(&f, "before").map_err(|e| e.to_string())?;
    let store = Store::open(ws.path(), None, false).map_err(|e| e.to_string())?;

    let cmd = vec![
        "sh".to_string(),
        "-c".to_string(),
        "printf after > out.txt".to_string(),
    ];
    let (code, _, _, rolled_back) = store
        .run_command(&cmd, true, None)
        .map_err(|e| e.to_string())?;
    if code != 0 || rolled_back || fs::read_to_string(&f).unwrap() != "after" {
        return Err("successful run should keep changes".into());
    }
    Ok(())
}

fn t10_sqlite_btree_parser_and_delta() -> Result<(), String> {
    let db1 = build_synthetic_sqlite("users", 12, 4);
    let db2 = build_synthetic_sqlite("users", 0, 7);
    let s1 = inspect_sqlite_bytes(&db1).ok_or("failed to parse db1")?;
    let s2 = inspect_sqlite_bytes(&db2).ok_or("failed to parse db2")?;
    if s1.tables.get("users").copied() != Some(12) {
        return Err(format!("expected 12 rows, got {:?}", s1.tables));
    }
    let delta = diff_sqlite("data/app.db", &s1, &s2).ok_or("expected sqlite delta")?;
    if delta.table_deltas.len() != 1 || !delta.table_deltas[0].destructive {
        return Err("expected destructive delta for users 12 -> 0".into());
    }
    Ok(())
}

fn t11_sqlite_wal_atomic_rollback() -> Result<(), String> {
    let ws = TempWorkspace::new("t11");
    let db_path = ws.path().join("app.db");
    let wal_path = ws.path().join("app.db-wal");
    fs::write(&db_path, build_synthetic_sqlite("orders", 5, 1)).map_err(|e| e.to_string())?;
    fs::write(&wal_path, b"wal-frame-v1").map_err(|e| e.to_string())?;

    let store = Store::open(ws.path(), None, false).map_err(|e| e.to_string())?;
    let meta = store.snap("with-db", None).map_err(|e| e.to_string())?;
    if meta.sqlite_files != 1 {
        return Err(format!("expected 1 sqlite file, got {}", meta.sqlite_files));
    }

    // Corrupt DB + add stray -shm file
    fs::write(&db_path, build_synthetic_sqlite("orders", 0, 9)).map_err(|e| e.to_string())?;
    fs::write(ws.path().join("app.db-shm"), b"stray-shm").map_err(|e| e.to_string())?;
    let head = store.load_snapshot(1).map_err(|e| e.to_string())?;
    let live = store.scan_live_entries().map_err(|e| e.to_string())?;
    let diff = Store::diff_entries(&head.entries, &live);
    if diff.sqlite_deltas.is_empty() {
        return Err("expected sqlite delta in workspace diff".into());
    }

    store.undo(1, false).map_err(|e| e.to_string())?;
    if ws.path().join("app.db-shm").exists() {
        return Err("stray -shm file should be removed on undo".into());
    }
    let restored = inspect_sqlite_bytes(&fs::read(&db_path).unwrap()).ok_or("parse restored")?;
    if restored.tables.get("orders").copied() != Some(5) {
        return Err("restored SQLite table should have 5 rows".into());
    }
    Ok(())
}

fn t12_fork_create_diff_apply_clean() -> Result<(), String> {
    let ws = TempWorkspace::new("t12");
    fs::create_dir_all(ws.path().join("node_modules/pkg")).map_err(|e| e.to_string())?;
    fs::write(
        ws.path().join("node_modules/pkg/index.js"),
        "module.exports = 1;",
    )
    .map_err(|e| e.to_string())?;
    fs::write(ws.path().join("main.rs"), "fn main() {}\n").map_err(|e| e.to_string())?;

    let store = Store::open(ws.path(), None, false).map_err(|e| e.to_string())?;
    let info = fork_create(&store, "agent-a", None).map_err(|e| e.to_string())?;
    if info.files_cloned < 2 {
        return Err("fork did not clone files including node_modules".into());
    }
    if fork_list(&store).map_err(|e| e.to_string())?.len() != 1 {
        return Err("fork_list count mismatch".into());
    }

    // Mutate inside fork
    fs::write(
        info.path.join("main.rs"),
        "fn main() { println!(\"from fork\"); }\n",
    )
    .map_err(|e| e.to_string())?;
    let diff = fork_diff(&store, "agent-a").map_err(|e| e.to_string())?;
    if diff.modified != vec!["main.rs".to_string()] {
        return Err(format!("unexpected fork diff: {:?}", diff.modified));
    }

    let (pre_id, _) = fork_apply(&store, "agent-a").map_err(|e| e.to_string())?;
    if pre_id == 0
        || !fs::read_to_string(ws.path().join("main.rs"))
            .unwrap()
            .contains("from fork")
    {
        return Err("fork apply failed".into());
    }

    let cleaned = fork_clean(&store, None).map_err(|e| e.to_string())?;
    if cleaned != 1 {
        return Err("fork clean did not remove 1 fork".into());
    }
    Ok(())
}

fn t13_hook_pre_tool_snapshot() -> Result<(), String> {
    let ws = TempWorkspace::new("t13");
    fs::write(ws.path().join("data.txt"), "precious").map_err(|e| e.to_string())?;
    let payload = r#"{"tool_name":"Bash","tool_input":{"command":"rm -rf build && sed -i 's/a/b/' data.txt"}}"#;
    match evaluate_hook_payload(payload, ws.path(), true).map_err(|e| e.to_string())? {
        HookAction::Snapshotted(1, _) => Ok(()),
        other => Err(format!("expected Snapshotted(1), got {:?}", other)),
    }
}

fn t14_hook_blocks_catastrophic() -> Result<(), String> {
    let ws = TempWorkspace::new("t14");
    let payload = r#"{"tool_name":"Bash","tool_input":{"command":"rm -rf /*"}}"#;
    match evaluate_hook_payload(payload, ws.path(), true).map_err(|e| e.to_string())? {
        HookAction::Blocked(_) => Ok(()),
        other => Err(format!("expected Blocked, got {:?}", other)),
    }
}

fn t15_mcp_jsonrpc_roundtrip() -> Result<(), String> {
    let ws = TempWorkspace::new("t15");
    fs::write(ws.path().join("hello.txt"), "world").map_err(|e| e.to_string())?;

    let list = handle_mcp_request(
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        ws.path(),
    )
    .ok_or("missing tools/list response")?;
    if !list.contains("stepback_snap") || !list.contains("stepback_fork_create") {
        return Err("tools/list missing expected tools".into());
    }
    let call = handle_mcp_request(
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"stepback_snap","arguments":{"message":"from-mcp"}}}"#,
        ws.path(),
    )
    .ok_or("missing tools/call response")?;
    if !call.contains("Snapshot #1 created") {
        return Err(format!("unexpected mcp snap response: {}", call));
    }
    Ok(())
}

fn t16_gc_reclaims_unreferenced_blobs() -> Result<(), String> {
    let ws = TempWorkspace::new("t16");
    let f = ws.path().join("blob.txt");
    let store = Store::open(ws.path(), None, false).map_err(|e| e.to_string())?;
    for i in 0..5 {
        fs::write(&f, format!("version-{}", i)).map_err(|e| e.to_string())?;
        store
            .snap(&format!("s{}", i), None)
            .map_err(|e| e.to_string())?;
    }
    let (removed_snaps, removed_blobs) = store.gc(2).map_err(|e| e.to_string())?;
    if removed_snaps != 3 || removed_blobs != 3 {
        return Err(format!(
            "expected 3 snaps & 3 blobs reclaimed, got {} & {}",
            removed_snaps, removed_blobs
        ));
    }
    Ok(())
}

fn t17_stepbackignore_globs_and_negation() -> Result<(), String> {
    let ws = TempWorkspace::new("t17");
    fs::write(
        ws.path().join(".stepbackignore"),
        "# skip build artifacts\ntarget/\n*.log\n!keep.log\n",
    )
    .map_err(|e| e.to_string())?;
    fs::create_dir_all(ws.path().join("target/debug")).map_err(|e| e.to_string())?;
    fs::write(ws.path().join("target/debug/bin"), "huge").map_err(|e| e.to_string())?;
    fs::write(ws.path().join("debug.log"), "skip").map_err(|e| e.to_string())?;
    fs::write(ws.path().join("keep.log"), "important").map_err(|e| e.to_string())?;
    fs::write(ws.path().join(".env"), "KEY=1").map_err(|e| e.to_string())?;

    let store = Store::open(ws.path(), None, false).map_err(|e| e.to_string())?;
    let meta = store.snap("with-ignore", None).map_err(|e| e.to_string())?;
    let snap = store.load_snapshot(meta.id).map_err(|e| e.to_string())?;
    if snap.entries.contains_key("target/debug/bin") || snap.entries.contains_key("debug.log") {
        return Err("ignored paths were captured despite .stepbackignore".into());
    }
    if !snap.entries.contains_key("keep.log") || !snap.entries.contains_key(".env") {
        return Err("negated keep.log or .env missing from snapshot".into());
    }
    Ok(())
}

fn t18_sqlite_wal_live_frame_overlay() -> Result<(), String> {
    let ws = TempWorkspace::new("t18");
    let db_path = ws.path().join("wal_app.db");
    let wal_path = ws.path().join("wal_app.db-wal");

    // Base DB has 3 rows; uncheckpointed WAL frame commits page 2 with 9 rows!
    let base = build_synthetic_sqlite("sessions", 3, 1);
    let updated = build_synthetic_sqlite("sessions", 9, 2);
    fs::write(&db_path, &base).map_err(|e| e.to_string())?;

    let mut wal = vec![0u8; 32 + 24 + 4096];
    wal[0..4].copy_from_slice(&0x377f_0682u32.to_be_bytes()); // WAL magic
    wal[4..8].copy_from_slice(&3_007_000u32.to_be_bytes());
    wal[8..12].copy_from_slice(&4096u32.to_be_bytes());
    wal[16..24].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]); // salt1 + salt2
                                                            // Frame 1: page_no = 2, db_size_after_commit = 2, matching salt
    wal[32..36].copy_from_slice(&2u32.to_be_bytes());
    wal[36..40].copy_from_slice(&2u32.to_be_bytes());
    wal[40..48].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
    wal[56..56 + 4096].copy_from_slice(&updated[4096..8192]);
    fs::write(&wal_path, &wal).map_err(|e| e.to_string())?;

    let summary =
        crate::sqlite_inspect::inspect_sqlite(&db_path).ok_or("inspect_sqlite failed on WAL DB")?;
    if summary.journal_mode != "wal" || summary.tables.get("sessions").copied() != Some(9) {
        return Err(format!("WAL overlay failed: {:?}", summary));
    }
    Ok(())
}

pub fn run_bench() -> Result<(), String> {
    let ws = TempWorkspace::new("bench");
    let file_count = 500usize;
    for dir_i in 0..10 {
        let sub = ws.path().join(format!("pkg_{:02}", dir_i));
        fs::create_dir_all(&sub).map_err(|e| e.to_string())?;
        for f_i in 0..50 {
            let content = format!(
                "// generated bench file {}/{}\npub fn val() -> usize {{ {} }}\n",
                dir_i,
                f_i,
                dir_i * 50 + f_i
            );
            fs::write(sub.join(format!("mod_{:02}.rs", f_i)), content)
                .map_err(|e| e.to_string())?;
        }
    }
    fs::write(
        ws.path().join("local.db"),
        build_synthetic_sqlite("items", 50, 1),
    )
    .map_err(|e| e.to_string())?;

    let store = Store::open(ws.path(), None, false).map_err(|e| e.to_string())?;

    let t0 = Instant::now();
    let m1 = store.snap("bench-cold", None).map_err(|e| e.to_string())?;
    let cold_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // Modify 5 files + SQLite DB
    for i in 0..5 {
        fs::write(
            ws.path().join(format!("pkg_00/mod_{:02}.rs", i)),
            format!("// mutated {}\n", i),
        )
        .map_err(|e| e.to_string())?;
    }
    fs::write(
        ws.path().join("local.db"),
        build_synthetic_sqlite("items", 10, 2),
    )
    .map_err(|e| e.to_string())?;

    let t1 = Instant::now();
    let m2 = store.snap("bench-warm", None).map_err(|e| e.to_string())?;
    let warm_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let t2 = Instant::now();
    let _ = store.undo(1, false).map_err(|e| e.to_string())?;
    let undo_ms = t2.elapsed().as_secs_f64() * 1000.0;

    let t3 = Instant::now();
    let finfo = fork_create(&store, "bench-fork", None).map_err(|e| e.to_string())?;
    let fork_ms = t3.elapsed().as_secs_f64() * 1000.0;

    println!("stepback benchmark ({} files + 1 SQLite DB):", file_count);
    println!(
        "  cold snap  : {:.2} ms ({:.0} files/sec, strategy={}, new={})",
        cold_ms,
        (m1.file_count as f64) / (cold_ms / 1000.0),
        m1.strategy,
        m1.new_blobs
    );
    println!(
        "  warm snap  : {:.2} ms ({:.0} files/sec, new={}, reused={})",
        warm_ms,
        (m2.file_count as f64) / (warm_ms / 1000.0),
        m2.new_blobs,
        m2.reused_blobs
    );
    println!("  undo (6 Δ) : {:.2} ms", undo_ms);
    println!(
        "  fork create: {:.2} ms ({:.0} files/sec, strategy={})",
        fork_ms,
        (finfo.files_cloned as f64) / (fork_ms / 1000.0),
        finfo.strategy
    );
    Ok(())
}
