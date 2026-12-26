use std::io::{self, Read};
use std::path::Path;

use crate::engine::Store;
use crate::json::{escape_json, extract_json_string};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookAction {
    Allow,
    Snapshotted(u64, String),
    Blocked(String),
}

const CATASTROPHIC_PATTERNS: &[&str] = &[
    "rm -rf / ",
    "rm -rf /*",
    "rm -rf ~",
    "rm -rf $HOME",
    "mkfs.",
    "dd if=/dev/zero of=/dev/",
    ":(){ :|:& };:",
];

const RISKY_PATTERNS: &[&str] = &[
    "rm -rf",
    "rm -r ",
    "git reset --hard",
    "git clean -f",
    "git checkout --",
    "drop table",
    "drop database",
    "truncate table",
    "delete from",
    "prisma migrate reset",
    "alembic downgrade",
    "sed -i",
    "chmod -r",
    "chown -r",
    "mv ",
    "npm install",
    "cargo update",
];

pub fn evaluate_hook_payload(
    payload: &str,
    root: &Path,
    block_catastrophic: bool,
) -> io::Result<HookAction> {
    let tool = extract_json_string(payload, "tool_name")
        .or_else(|| extract_json_string(payload, "tool"))
        .unwrap_or_default();
    let command = extract_json_string(payload, "command").unwrap_or_default();
    let file_path = extract_json_string(payload, "file_path")
        .or_else(|| extract_json_string(payload, "path"))
        .unwrap_or_default();

    let cmd_trimmed = command.trim();
    let cmd_lower = cmd_trimmed.to_lowercase();

    if block_catastrophic
        && !cmd_trimmed.is_empty()
        && (cmd_trimmed == "rm -rf /"
            || cmd_trimmed.ends_with(" rm -rf /")
            || CATASTROPHIC_PATTERNS
                .iter()
                .any(|p| cmd_trimmed.contains(p) || cmd_lower.contains(&p.to_lowercase())))
    {
        return Ok(HookAction::Blocked(format!(
            "catastrophic command blocked by stepback: {}",
            cmd_trimmed
        )));
    }

    let is_write_tool = matches!(
        tool.as_str(),
        "Write" | "Edit" | "MultiEdit" | "write_file" | "edit_file" | "NotebookEdit"
    );
    let is_risky_cmd = RISKY_PATTERNS.iter().any(|p| cmd_lower.contains(p));

    if !is_write_tool && !is_risky_cmd {
        return Ok(HookAction::Allow);
    }

    let label = if !cmd_trimmed.is_empty() {
        let short: String = cmd_trimmed.chars().take(60).collect();
        format!("auto:pre-tool {}: {}", tool, short)
    } else if !file_path.is_empty() {
        format!("auto:pre-tool {}: {}", tool, file_path)
    } else {
        format!("auto:pre-tool {}", tool)
    };

    let store = Store::open(root, None, false)?;
    let meta = store.snap(&label, None)?;
    Ok(HookAction::Snapshotted(meta.id, label))
}

pub fn run_pre_tool_hook(root: &Path, block_catastrophic: bool) -> io::Result<i32> {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    match evaluate_hook_payload(&input, root, block_catastrophic)? {
        HookAction::Allow => {
            println!("{{\"decision\":\"allow\"}}");
            Ok(0)
        }
        HookAction::Snapshotted(id, label) => {
            println!(
                "{{\"decision\":\"allow\",\"snapshot_id\":{},\"message\":{},\"recovery\":\"stepback undo\"}}",
                id,
                escape_json(&label)
            );
            Ok(0)
        }
        HookAction::Blocked(reason) => {
            eprintln!("stepback hook blocked: {}", reason);
            println!(
                "{{\"decision\":\"block\",\"reason\":{}}}",
                escape_json(&reason)
            );
            Ok(2)
        }
    }
}
