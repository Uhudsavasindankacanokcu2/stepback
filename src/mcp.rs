use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

use crate::engine::Store;
use crate::fork::{fork_apply, fork_create, fork_diff};
use crate::json::{
    escape_json, extract_json_bool, extract_json_id, extract_json_string, extract_json_u64,
};
use crate::sqlite_inspect::inspect_sqlite;

pub fn handle_mcp_request(line: &str, default_root: &Path) -> Option<String> {
    let method = extract_json_string(line, "method")?;
    let id = extract_json_id(line);

    if method == "notifications/initialized" || id.is_none() {
        return None;
    }
    let id = id.unwrap();

    match method.as_str() {
        "initialize" => Some(format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{{\"tools\":{{}}}},\"serverInfo\":{{\"name\":\"stepback\",\"version\":\"1.1.0\"}}}}}}",
            id
        )),
        "tools/list" => Some(format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"tools\":[{{\"name\":\"stepback_snap\",\"description\":\"Create an instant Copy-on-Write workspace + SQLite snapshot\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{\"path\":{{\"type\":\"string\"}},\"message\":{{\"type\":\"string\"}},\"tag\":{{\"type\":\"string\"}}}}}}}},{{\"name\":\"stepback_undo\",\"description\":\"Roll back workspace and SQLite databases to a previous snapshot\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{\"path\":{{\"type\":\"string\"}},\"steps\":{{\"type\":\"integer\"}},\"dry_run\":{{\"type\":\"boolean\"}}}}}}}},{{\"name\":\"stepback_redo\",\"description\":\"Step forward to a newer snapshot on the timeline\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{\"path\":{{\"type\":\"string\"}},\"steps\":{{\"type\":\"integer\"}}}}}}}},{{\"name\":\"stepback_diff\",\"description\":\"Show file and SQLite table/row-count deltas since HEAD\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{\"path\":{{\"type\":\"string\"}}}}}}}},{{\"name\":\"stepback_fork_create\",\"description\":\"Create an isolated Copy-on-Write workspace fork (including ignored dirs and DBs)\",\"inputSchema\":{{\"type\":\"object\",\"required\":[\"name\"],\"properties\":{{\"path\":{{\"type\":\"string\"}},\"name\":{{\"type\":\"string\"}}}}}}}},{{\"name\":\"stepback_fork_diff\",\"description\":\"Diff an isolated fork against the live workspace\",\"inputSchema\":{{\"type\":\"object\",\"required\":[\"name\"],\"properties\":{{\"path\":{{\"type\":\"string\"}},\"name\":{{\"type\":\"string\"}}}}}}}},{{\"name\":\"stepback_fork_apply\",\"description\":\"Snapshot workspace and apply changes from a fork\",\"inputSchema\":{{\"type\":\"object\",\"required\":[\"name\"],\"properties\":{{\"path\":{{\"type\":\"string\"}},\"name\":{{\"type\":\"string\"}}}}}}}},{{\"name\":\"stepback_sqlite_inspect\",\"description\":\"Inspect SQLite3 database tables and row counts in pure Rust\",\"inputSchema\":{{\"type\":\"object\",\"required\":[\"file\"],\"properties\":{{\"file\":{{\"type\":\"string\"}}}}}}}}]}}}}",
            id
        )),
        "tools/call" => {
            let name = extract_json_string(line, "name").unwrap_or_default();
            let root_str = extract_json_string(line, "path");
            let root = root_str
                .as_deref()
                .map(Path::new)
                .unwrap_or(default_root);
            let result = dispatch_tool(&name, line, root);
            match result {
                Ok(text) => Some(format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":{}}}]}}}}",
                    id,
                    escape_json(&text)
                )),
                Err(err) => Some(format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"isError\":true,\"content\":[{{\"type\":\"text\",\"text\":{}}}]}}}}",
                    id,
                    escape_json(&err)
                )),
            }
        }
        _ => Some(format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}",
            id
        )),
    }
}

fn dispatch_tool(name: &str, raw: &str, root: &Path) -> Result<String, String> {
    match name {
        "stepback_snap" => {
            let store = Store::open(root, None, false).map_err(|e| e.to_string())?;
            let msg = extract_json_string(raw, "message").unwrap_or_else(|| "mcp snapshot".into());
            let tag = extract_json_string(raw, "tag");
            let meta = store
                .snap(&msg, tag.as_deref())
                .map_err(|e| e.to_string())?;
            Ok(format!(
                "Snapshot #{} created ({} files, {} sqlite DBs, strategy={})",
                meta.id, meta.file_count, meta.sqlite_files, meta.strategy
            ))
        }
        "stepback_undo" => {
            let store = Store::open(root, None, false).map_err(|e| e.to_string())?;
            let steps = extract_json_u64(raw, "steps").unwrap_or(1) as usize;
            let dry_run = extract_json_bool(raw, "dry_run").unwrap_or(false);
            let (id, diff) = store.undo(steps, dry_run).map_err(|e| e.to_string())?;
            Ok(format!(
                "Restored snapshot #{} (dry_run={}):\n{}",
                id,
                dry_run,
                diff.format_human()
            ))
        }
        "stepback_redo" => {
            let store = Store::open(root, None, false).map_err(|e| e.to_string())?;
            let steps = extract_json_u64(raw, "steps").unwrap_or(1) as usize;
            let (id, diff) = store.redo(steps, false).map_err(|e| e.to_string())?;
            Ok(format!(
                "Redid to snapshot #{}:\n{}",
                id,
                diff.format_human()
            ))
        }
        "stepback_diff" => {
            let store = Store::open(root, None, false).map_err(|e| e.to_string())?;
            let head_id = store.resolve_ref("HEAD").map_err(|e| e.to_string())?;
            let head = store.load_snapshot(head_id).map_err(|e| e.to_string())?;
            let live = store.scan_live_entries().map_err(|e| e.to_string())?;
            let diff = Store::diff_entries(&head.entries, &live);
            Ok(diff.format_human())
        }
        "stepback_fork_create" => {
            let store = Store::open(root, None, false).map_err(|e| e.to_string())?;
            let fname = extract_json_string(raw, "name").ok_or("missing name")?;
            let info = fork_create(&store, &fname, None).map_err(|e| e.to_string())?;
            Ok(format!(
                "Fork '{}' created at {} ({} items, strategy={})",
                info.name,
                info.path.display(),
                info.files_cloned,
                info.strategy
            ))
        }
        "stepback_fork_diff" => {
            let store = Store::open(root, None, false).map_err(|e| e.to_string())?;
            let fname = extract_json_string(raw, "name").ok_or("missing name")?;
            let diff = fork_diff(&store, &fname).map_err(|e| e.to_string())?;
            Ok(diff.format_human())
        }
        "stepback_fork_apply" => {
            let store = Store::open(root, None, false).map_err(|e| e.to_string())?;
            let fname = extract_json_string(raw, "name").ok_or("missing name")?;
            let (pre_id, diff) = fork_apply(&store, &fname).map_err(|e| e.to_string())?;
            Ok(format!(
                "Applied fork '{}' (pre-apply checkpoint #{}):\n{}",
                fname,
                pre_id,
                diff.format_human()
            ))
        }
        "stepback_sqlite_inspect" => {
            let f = extract_json_string(raw, "file").ok_or("missing file")?;
            let summary = inspect_sqlite(Path::new(&f)).ok_or("not a valid SQLite3 file")?;
            let mut lines = vec![format!(
                "page_size={} pages={} change_counter={} journal={}",
                summary.page_size, summary.page_count, summary.change_counter, summary.journal_mode
            )];
            for (t, r) in &summary.tables {
                lines.push(format!("  table {}: {} rows", t, r));
            }
            Ok(lines.join("\n"))
        }
        other => Err(format!("unknown tool: {}", other)),
    }
}

pub fn serve_stdio(default_root: &Path) -> io::Result<()> {
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = io::stdout();
    let mut out = stdout.lock();

    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(len_str) = trimmed.strip_prefix("Content-Length:") {
            let len: usize = len_str.trim().parse().unwrap_or(0);
            // Skip remaining headers until empty line
            loop {
                let mut hdr = String::new();
                if reader.read_line(&mut hdr)? == 0 || hdr.trim().is_empty() {
                    break;
                }
            }
            let mut buf = vec![0u8; len];
            io::Read::read_exact(&mut reader, &mut buf)?;
            let body = String::from_utf8_lossy(&buf);
            if let Some(resp) = handle_mcp_request(&body, default_root) {
                write!(out, "Content-Length: {}\r\n\r\n{}", resp.len(), resp)?;
                out.flush()?;
            }
        } else if let Some(resp) = handle_mcp_request(trimmed, default_root) {
            writeln!(out, "{}", resp)?;
            out.flush()?;
        }
    }
    Ok(())
}
