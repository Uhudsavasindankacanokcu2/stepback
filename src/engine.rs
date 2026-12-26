use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::cow::{
    apply_mode, file_mode, restore_blob, sha256_file, store_blob, write_atomic, CloneStrategy,
};
use crate::json::escape_json;
use crate::sqlite_inspect::{
    decode_summary, diff_sqlite, encode_summary, inspect_sqlite, is_sqlite_file, SqliteDelta,
    SqliteSummary,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Symlink,
    Dir,
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub path: String,
    pub kind: EntryKind,
    pub mode: u32,
    pub size: u64,
    pub hash: String,
    pub link_target: String,
    pub sqlite: Option<SqliteSummary>,
}

#[derive(Debug, Clone)]
pub struct SnapshotMeta {
    pub id: u64,
    pub timestamp: u64,
    pub message: String,
    pub tag: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub new_blobs: usize,
    pub reused_blobs: usize,
    pub strategy: String,
    pub sqlite_files: usize,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub meta: SnapshotMeta,
    pub entries: BTreeMap<String, FileEntry>,
}

#[derive(Debug, Clone)]
pub struct State {
    pub next_id: u64,
    pub head_index: Option<usize>,
    pub timeline: Vec<u64>,
    pub tags: BTreeMap<String, u64>,
}

#[derive(Debug, Clone)]
pub struct WorkspaceDiff {
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub deleted: Vec<String>,
    pub sqlite_deltas: Vec<SqliteDelta>,
}

impl WorkspaceDiff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.modified.is_empty()
            && self.deleted.is_empty()
            && self.sqlite_deltas.is_empty()
    }

    pub fn to_json(&self) -> String {
        let fmt_vec = |v: &[String]| -> String {
            let items: Vec<String> = v.iter().map(|s| escape_json(s)).collect();
            format!("[{}]", items.join(","))
        };
        let mut sq = Vec::new();
        for d in &self.sqlite_deltas {
            let mut tds = Vec::new();
            for t in &d.table_deltas {
                let b = t
                    .before
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "null".to_string());
                let a = t
                    .after
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "null".to_string());
                tds.push(format!(
                    "{{\"table\":{},\"before\":{},\"after\":{},\"destructive\":{}}}",
                    escape_json(&t.table),
                    b,
                    a,
                    t.destructive
                ));
            }
            sq.push(format!(
                "{{\"path\":{},\"change_counter_before\":{},\"change_counter_after\":{},\"tables\":[{}]}}",
                escape_json(&d.path),
                d.change_counter_before,
                d.change_counter_after,
                tds.join(",")
            ));
        }
        format!(
            "{{\"added\":{},\"modified\":{},\"deleted\":{},\"sqlite_deltas\":[{}]}}",
            fmt_vec(&self.added),
            fmt_vec(&self.modified),
            fmt_vec(&self.deleted),
            sq.join(",")
        )
    }

    pub fn format_human(&self) -> String {
        if self.is_empty() {
            return "No changes.".to_string();
        }
        let mut lines = Vec::new();
        for p in &self.added {
            lines.push(format!("  + {}", p));
        }
        for p in &self.modified {
            lines.push(format!("  ~ {}", p));
        }
        for p in &self.deleted {
            lines.push(format!("  - {}", p));
        }
        for d in &self.sqlite_deltas {
            lines.push(format!(
                "  [SQLite] {} (change_counter {} -> {})",
                d.path, d.change_counter_before, d.change_counter_after
            ));
            for td in &d.table_deltas {
                let b = td
                    .before
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "missing".to_string());
                let a = td
                    .after
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "DROPPED".to_string());
                let flag = if td.destructive { " [DESTRUCTIVE]" } else { "" };
                lines.push(format!(
                    "      table {}: {} -> {} rows{}",
                    td.table, b, a, flag
                ));
            }
        }
        lines.join("\n")
    }
}

#[derive(Debug, Clone)]
struct IgnoreRule {
    negated: bool,
    dir_only: bool,
    pattern: String,
}

pub struct Store {
    pub root: PathBuf,
    pub store_dir: PathBuf,
    pub include_git: bool,
    ignore_rules: Vec<IgnoreRule>,
}

impl Store {
    pub fn open(root: &Path, custom_store: Option<&Path>, include_git: bool) -> io::Result<Self> {
        let root = fs::canonicalize(root)?;
        let store_dir = match custom_store {
            Some(p) => p.to_path_buf(),
            None => root.join(".stepback"),
        };
        let ignore_rules = load_ignore_rules(&root.join(".stepbackignore"));
        Ok(Self {
            root,
            store_dir,
            include_git,
            ignore_rules,
        })
    }

    pub fn objects_dir(&self) -> PathBuf {
        self.store_dir.join("objects")
    }

    pub fn snapshots_dir(&self) -> PathBuf {
        self.store_dir.join("snapshots")
    }

    pub fn forks_dir(&self) -> PathBuf {
        self.store_dir.join("forks")
    }

    pub fn state_path(&self) -> PathBuf {
        self.store_dir.join("state.tsv")
    }

    pub fn init(&self) -> io::Result<()> {
        fs::create_dir_all(self.objects_dir())?;
        fs::create_dir_all(self.snapshots_dir())?;
        fs::create_dir_all(self.forks_dir())?;
        if !self.state_path().exists() {
            self.save_state(&State {
                next_id: 1,
                head_index: None,
                timeline: Vec::new(),
                tags: BTreeMap::new(),
            })?;
        }
        Ok(())
    }

    pub fn load_state(&self) -> io::Result<State> {
        if !self.state_path().exists() {
            return Ok(State {
                next_id: 1,
                head_index: None,
                timeline: Vec::new(),
                tags: BTreeMap::new(),
            });
        }
        let raw = fs::read_to_string(self.state_path())?;
        let mut next_id = 1u64;
        let mut head_index = None;
        let mut timeline = Vec::new();
        let mut tags = BTreeMap::new();
        for line in raw.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            match parts.first().copied() {
                Some("next_id") if parts.len() >= 2 => {
                    next_id = parts[1].parse().unwrap_or(1);
                }
                Some("head_index") if parts.len() >= 2 => {
                    head_index = if parts[1] == "none" {
                        None
                    } else {
                        parts[1].parse().ok()
                    };
                }
                Some("timeline") if parts.len() >= 2 && !parts[1].is_empty() => {
                    for s in parts[1].split(',') {
                        if let Ok(id) = s.parse::<u64>() {
                            timeline.push(id);
                        }
                    }
                }
                Some("tag") if parts.len() >= 3 => {
                    if let Ok(id) = parts[2].parse::<u64>() {
                        tags.insert(parts[1].to_string(), id);
                    }
                }
                _ => {}
            }
        }
        Ok(State {
            next_id,
            head_index,
            timeline,
            tags,
        })
    }

    pub fn save_state(&self, st: &State) -> io::Result<()> {
        let mut out = String::new();
        out.push_str(&format!("next_id\t{}\n", st.next_id));
        match st.head_index {
            Some(idx) => out.push_str(&format!("head_index\t{}\n", idx)),
            None => out.push_str("head_index\tnone\n"),
        }
        let tl: Vec<String> = st.timeline.iter().map(|id| id.to_string()).collect();
        out.push_str(&format!("timeline\t{}\n", tl.join(",")));
        for (k, v) in &st.tags {
            out.push_str(&format!("tag\t{}\t{}\n", k.replace(['\t', '\n'], "_"), v));
        }
        write_atomic(&self.state_path(), out.as_bytes())
    }

    pub fn should_skip_rel(&self, rel: &str) -> bool {
        if rel == ".stepback" || rel.starts_with(".stepback/") {
            return true;
        }
        if !self.include_git && (rel == ".git" || rel.starts_with(".git/")) {
            return true;
        }
        if self.ignore_rules.is_empty() {
            return false;
        }
        let mut ignored = false;
        for rule in &self.ignore_rules {
            if matches_ignore_rule(rel, rule) {
                ignored = !rule.negated;
            }
        }
        ignored
    }

    pub fn snap(&self, message: &str, tag: Option<&str>) -> io::Result<SnapshotMeta> {
        self.init()?;
        let mut st = self.load_state()?;
        let id = st.next_id;
        st.next_id += 1;

        let mut entries = BTreeMap::new();
        let mut new_blobs = 0usize;
        let mut reused_blobs = 0usize;
        let mut total_bytes = 0u64;
        let mut sqlite_files = 0usize;
        let mut primary_strategy = CloneStrategy::ByteCopy;
        let mut saw_non_reuse = false;

        self.walk_capture(
            &self.root,
            Path::new(""),
            &mut entries,
            &mut new_blobs,
            &mut reused_blobs,
            &mut total_bytes,
            &mut sqlite_files,
            &mut primary_strategy,
            &mut saw_non_reuse,
        )?;

        let strat_label = if saw_non_reuse {
            primary_strategy.as_str().to_string()
        } else if reused_blobs > 0 {
            "cas-dedup".to_string()
        } else {
            "empty".to_string()
        };

        let meta = SnapshotMeta {
            id,
            timestamp: now_unix(),
            message: message.replace(['\t', '\n', '\r'], " "),
            tag: tag.unwrap_or("").replace(['\t', '\n', '\r'], "_"),
            file_count: entries
                .values()
                .filter(|e| e.kind != EntryKind::Dir)
                .count(),
            total_bytes,
            new_blobs,
            reused_blobs,
            strategy: strat_label,
            sqlite_files,
        };

        let snap = Snapshot {
            meta: meta.clone(),
            entries,
        };
        self.write_snapshot(&snap)?;

        // Truncate redo branch above current head_index
        if let Some(hi) = st.head_index {
            if hi + 1 < st.timeline.len() {
                st.timeline.truncate(hi + 1);
            }
        } else {
            st.timeline.clear();
        }
        st.timeline.push(id);
        st.head_index = Some(st.timeline.len() - 1);
        if let Some(t) = tag {
            if !t.is_empty() {
                st.tags.insert(t.to_string(), id);
            }
        }
        self.save_state(&st)?;
        Ok(meta)
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_capture(
        &self,
        dir: &Path,
        rel_prefix: &Path,
        entries: &mut BTreeMap<String, FileEntry>,
        new_blobs: &mut usize,
        reused_blobs: &mut usize,
        total_bytes: &mut u64,
        sqlite_files: &mut usize,
        primary_strategy: &mut CloneStrategy,
        saw_non_reuse: &mut bool,
    ) -> io::Result<()> {
        let mut children: Vec<PathBuf> = Vec::new();
        for item in fs::read_dir(dir)? {
            let item = item?;
            children.push(item.path());
        }
        children.sort();

        for full in children {
            let Some(name) = full.file_name() else {
                continue;
            };
            let rel_path = if rel_prefix.as_os_str().is_empty() {
                PathBuf::from(name)
            } else {
                rel_prefix.join(name)
            };
            let rel = path_to_slash(&rel_path);
            if self.should_skip_rel(&rel) {
                continue;
            }
            let sym_meta = fs::symlink_metadata(&full)?;
            let ft = sym_meta.file_type();
            if ft.is_symlink() {
                let target = fs::read_link(&full)?;
                entries.insert(
                    rel.clone(),
                    FileEntry {
                        path: rel,
                        kind: EntryKind::Symlink,
                        mode: 0o777,
                        size: 0,
                        hash: String::new(),
                        link_target: target.to_string_lossy().into_owned(),
                        sqlite: None,
                    },
                );
            } else if ft.is_dir() {
                let before_len = entries.len();
                self.walk_capture(
                    &full,
                    &rel_path,
                    entries,
                    new_blobs,
                    reused_blobs,
                    total_bytes,
                    sqlite_files,
                    primary_strategy,
                    saw_non_reuse,
                )?;
                if entries.len() == before_len {
                    // Preserve empty directories explicitly
                    entries.insert(
                        rel.clone(),
                        FileEntry {
                            path: rel,
                            kind: EntryKind::Dir,
                            mode: file_mode(&sym_meta),
                            size: 0,
                            hash: String::new(),
                            link_target: String::new(),
                            sqlite: None,
                        },
                    );
                }
            } else if ft.is_file() {
                let (hash, size, reused, strat) = store_blob(&full, &self.objects_dir())?;
                if reused {
                    *reused_blobs += 1;
                } else {
                    *new_blobs += 1;
                    if !*saw_non_reuse {
                        *primary_strategy = strat;
                        *saw_non_reuse = true;
                    }
                }
                *total_bytes += size;
                let sqlite = if is_sqlite_file(&full) {
                    *sqlite_files += 1;
                    inspect_sqlite(&full)
                } else {
                    None
                };
                entries.insert(
                    rel.clone(),
                    FileEntry {
                        path: rel,
                        kind: EntryKind::File,
                        mode: file_mode(&sym_meta),
                        size,
                        hash,
                        link_target: String::new(),
                        sqlite,
                    },
                );
            }
        }
        Ok(())
    }

    pub fn write_snapshot(&self, snap: &Snapshot) -> io::Result<()> {
        let mut out = String::new();
        out.push_str(&format!(
            "#META\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            snap.meta.id,
            snap.meta.timestamp,
            snap.meta.file_count,
            snap.meta.total_bytes,
            snap.meta.new_blobs,
            snap.meta.reused_blobs,
            snap.meta.strategy,
            snap.meta.sqlite_files,
            snap.meta.tag,
            snap.meta.message
        ));
        for e in snap.entries.values() {
            let kind = match e.kind {
                EntryKind::File => "F",
                EntryKind::Symlink => "L",
                EntryKind::Dir => "D",
            };
            let sq = e.sqlite.as_ref().map(encode_summary).unwrap_or_default();
            let payload = if e.kind == EntryKind::Symlink {
                &e.link_target
            } else {
                &e.hash
            };
            out.push_str(&format!(
                "{}\t{:o}\t{}\t{}\t{}\t{}\n",
                kind,
                e.mode,
                e.size,
                payload.replace('\t', " "),
                sq,
                e.path
            ));
        }
        let path = self
            .snapshots_dir()
            .join(format!("{:06}.snap", snap.meta.id));
        write_atomic(&path, out.as_bytes())
    }

    pub fn load_snapshot(&self, id: u64) -> io::Result<Snapshot> {
        let path = self.snapshots_dir().join(format!("{:06}.snap", id));
        let raw = fs::read_to_string(&path)?;
        let mut meta = SnapshotMeta {
            id,
            timestamp: 0,
            message: String::new(),
            tag: String::new(),
            file_count: 0,
            total_bytes: 0,
            new_blobs: 0,
            reused_blobs: 0,
            strategy: String::new(),
            sqlite_files: 0,
        };
        let mut entries = BTreeMap::new();
        for line in raw.lines() {
            if let Some(rest) = line.strip_prefix("#META\t") {
                let p: Vec<&str> = rest.splitn(10, '\t').collect();
                if p.len() >= 10 {
                    meta.id = p[0].parse().unwrap_or(id);
                    meta.timestamp = p[1].parse().unwrap_or(0);
                    meta.file_count = p[2].parse().unwrap_or(0);
                    meta.total_bytes = p[3].parse().unwrap_or(0);
                    meta.new_blobs = p[4].parse().unwrap_or(0);
                    meta.reused_blobs = p[5].parse().unwrap_or(0);
                    meta.strategy = p[6].to_string();
                    meta.sqlite_files = p[7].parse().unwrap_or(0);
                    meta.tag = p[8].to_string();
                    meta.message = p[9].to_string();
                }
                continue;
            }
            let p: Vec<&str> = line.splitn(6, '\t').collect();
            if p.len() < 6 {
                continue;
            }
            let kind = match p[0] {
                "F" => EntryKind::File,
                "L" => EntryKind::Symlink,
                "D" => EntryKind::Dir,
                _ => continue,
            };
            let mode = u32::from_str_radix(p[1], 8).unwrap_or(0o644);
            let size = p[2].parse().unwrap_or(0);
            let (hash, link_target) = if kind == EntryKind::Symlink {
                (String::new(), p[3].to_string())
            } else {
                (p[3].to_string(), String::new())
            };
            let sqlite = if p[4].is_empty() {
                None
            } else {
                decode_summary(p[4])
            };
            let rel = p[5].to_string();
            entries.insert(
                rel.clone(),
                FileEntry {
                    path: rel,
                    kind,
                    mode,
                    size,
                    hash,
                    link_target,
                    sqlite,
                },
            );
        }
        Ok(Snapshot { meta, entries })
    }

    pub fn resolve_ref(&self, spec: &str) -> io::Result<u64> {
        let st = self.load_state()?;
        if spec == "HEAD" || spec == "head" {
            let idx = st
                .head_index
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no snapshots yet"))?;
            return Ok(st.timeline[idx]);
        }
        if let Some(&id) = st.tags.get(spec) {
            return Ok(id);
        }
        let cleaned = spec.strip_prefix('#').unwrap_or(spec);
        cleaned.parse::<u64>().map_err(|_| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("unknown snapshot ref: {}", spec),
            )
        })
    }

    pub fn scan_live_entries(&self) -> io::Result<BTreeMap<String, FileEntry>> {
        let mut entries = BTreeMap::new();
        self.walk_scan_dir(&self.root, Path::new(""), &mut entries)?;
        Ok(entries)
    }

    pub fn scan_dir_entries(&self, base: &Path) -> io::Result<BTreeMap<String, FileEntry>> {
        let mut entries = BTreeMap::new();
        self.walk_scan_dir(base, Path::new(""), &mut entries)?;
        Ok(entries)
    }

    fn walk_scan_dir(
        &self,
        dir: &Path,
        rel_prefix: &Path,
        entries: &mut BTreeMap<String, FileEntry>,
    ) -> io::Result<()> {
        if !dir.exists() {
            return Ok(());
        }
        let mut children: Vec<PathBuf> = Vec::new();
        for item in fs::read_dir(dir)? {
            children.push(item?.path());
        }
        children.sort();
        for full in children {
            let Some(name) = full.file_name() else {
                continue;
            };
            let rel_path = if rel_prefix.as_os_str().is_empty() {
                PathBuf::from(name)
            } else {
                rel_prefix.join(name)
            };
            let rel = path_to_slash(&rel_path);
            if self.should_skip_rel(&rel) {
                continue;
            }
            let sym_meta = fs::symlink_metadata(&full)?;
            let ft = sym_meta.file_type();
            if ft.is_symlink() {
                let target = fs::read_link(&full)?;
                entries.insert(
                    rel.clone(),
                    FileEntry {
                        path: rel,
                        kind: EntryKind::Symlink,
                        mode: 0o777,
                        size: 0,
                        hash: String::new(),
                        link_target: target.to_string_lossy().into_owned(),
                        sqlite: None,
                    },
                );
            } else if ft.is_dir() {
                let before = entries.len();
                self.walk_scan_dir(&full, &rel_path, entries)?;
                if entries.len() == before {
                    entries.insert(
                        rel.clone(),
                        FileEntry {
                            path: rel,
                            kind: EntryKind::Dir,
                            mode: file_mode(&sym_meta),
                            size: 0,
                            hash: String::new(),
                            link_target: String::new(),
                            sqlite: None,
                        },
                    );
                }
            } else if ft.is_file() {
                let hash = sha256_file(&full)?;
                let sqlite = if is_sqlite_file(&full) {
                    inspect_sqlite(&full)
                } else {
                    None
                };
                entries.insert(
                    rel.clone(),
                    FileEntry {
                        path: rel,
                        kind: EntryKind::File,
                        mode: file_mode(&sym_meta),
                        size: sym_meta.len(),
                        hash,
                        link_target: String::new(),
                        sqlite,
                    },
                );
            }
        }
        Ok(())
    }

    pub fn diff_entries(
        before: &BTreeMap<String, FileEntry>,
        after: &BTreeMap<String, FileEntry>,
    ) -> WorkspaceDiff {
        let mut added = Vec::new();
        let mut modified = Vec::new();
        let mut deleted = Vec::new();
        let mut sqlite_deltas = Vec::new();

        for (path, a) in after {
            match before.get(path) {
                None => {
                    added.push(path.clone());
                }
                Some(b) => {
                    let changed = b.kind != a.kind
                        || b.hash != a.hash
                        || b.link_target != a.link_target
                        || (b.kind == EntryKind::File && b.mode != a.mode);
                    if changed {
                        modified.push(path.clone());
                    }
                    if let (Some(bsq), Some(asq)) = (&b.sqlite, &a.sqlite) {
                        if let Some(delta) = diff_sqlite(path, bsq, asq) {
                            sqlite_deltas.push(delta);
                        }
                    }
                }
            }
        }
        for path in before.keys() {
            if !after.contains_key(path) {
                deleted.push(path.clone());
            }
        }

        WorkspaceDiff {
            added,
            modified,
            deleted,
            sqlite_deltas,
        }
    }

    pub fn restore_snapshot_to_workspace(
        &self,
        snap: &Snapshot,
        dry_run: bool,
    ) -> io::Result<WorkspaceDiff> {
        let live = self.scan_live_entries()?;
        let diff = Self::diff_entries(&live, &snap.entries);
        if dry_run {
            return Ok(diff);
        }

        // 1. Delete live files/symlinks not present in target snapshot (including stray -wal/-shm files)
        for path in &diff.deleted {
            let target = self.root.join(path);
            if let Ok(m) = fs::symlink_metadata(&target) {
                if m.file_type().is_dir() {
                    let _ = fs::remove_dir_all(&target);
                } else {
                    let _ = fs::remove_file(&target);
                }
            }
        }

        // 2. Restore added & modified entries
        let mut to_restore: Vec<&String> = Vec::new();
        to_restore.extend(diff.added.iter());
        to_restore.extend(diff.modified.iter());

        for path in to_restore {
            let Some(entry) = snap.entries.get(path) else {
                continue;
            };
            let dst = self.root.join(path);
            if let Ok(m) = fs::symlink_metadata(&dst) {
                if m.file_type().is_dir() && entry.kind != EntryKind::Dir {
                    fs::remove_dir_all(&dst)?;
                } else if !m.file_type().is_dir() && entry.kind == EntryKind::Dir {
                    fs::remove_file(&dst)?;
                }
            }
            match entry.kind {
                EntryKind::Dir => {
                    fs::create_dir_all(&dst)?;
                    apply_mode(&dst, entry.mode);
                }
                EntryKind::Symlink => {
                    if let Some(p) = dst.parent() {
                        fs::create_dir_all(p)?;
                    }
                    let _ = fs::remove_file(&dst);
                    create_symlink(&entry.link_target, &dst)?;
                }
                EntryKind::File => {
                    restore_blob(&self.objects_dir(), &entry.hash, &dst, entry.mode)?;
                }
            }
        }

        // 3. Remove any empty directories that became orphaned
        let target_dirs = collect_parent_dirs(&snap.entries);
        cleanup_empty_dirs(&self.root, Path::new(""), &target_dirs, self)?;

        Ok(diff)
    }

    pub fn undo(&self, steps: usize, dry_run: bool) -> io::Result<(u64, WorkspaceDiff)> {
        let mut st = self.load_state()?;
        let head = st
            .head_index
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no snapshots to undo"))?;

        // Check if workspace has unsaved changes vs HEAD; if so, capture safety checkpoint so redo works cleanly
        let head_snap = self.load_snapshot(st.timeline[head])?;
        let live = self.scan_live_entries()?;
        let dirty = Self::diff_entries(&head_snap.entries, &live);

        let target_idx = if !dirty.is_empty() && !dry_run {
            let _ = self.snap("auto:pre-undo", None)?;
            st = self.load_state()?;
            let new_head = st.head_index.unwrap_or(0);
            if steps > new_head {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("cannot undo {} step(s); only {} available", steps, new_head),
                ));
            }
            new_head - steps
        } else {
            if steps > head {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("cannot undo {} step(s); only {} available", steps, head),
                ));
            }
            head - steps
        };

        let target_id = st.timeline[target_idx];
        let snap = self.load_snapshot(target_id)?;
        let diff = self.restore_snapshot_to_workspace(&snap, dry_run)?;
        if !dry_run {
            st.head_index = Some(target_idx);
            self.save_state(&st)?;
        }
        Ok((target_id, diff))
    }

    pub fn redo(&self, steps: usize, dry_run: bool) -> io::Result<(u64, WorkspaceDiff)> {
        let mut st = self.load_state()?;
        let head = st
            .head_index
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no snapshots yet"))?;
        let target_idx = head + steps;
        if target_idx >= st.timeline.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "cannot redo {} step(s); {} available",
                    steps,
                    st.timeline.len().saturating_sub(head + 1)
                ),
            ));
        }
        let target_id = st.timeline[target_idx];
        let snap = self.load_snapshot(target_id)?;
        let diff = self.restore_snapshot_to_workspace(&snap, dry_run)?;
        if !dry_run {
            st.head_index = Some(target_idx);
            self.save_state(&st)?;
        }
        Ok((target_id, diff))
    }

    pub fn restore_ref(&self, spec: &str, dry_run: bool) -> io::Result<(u64, WorkspaceDiff)> {
        let id = self.resolve_ref(spec)?;
        let snap = self.load_snapshot(id)?;
        let diff = self.restore_snapshot_to_workspace(&snap, dry_run)?;
        if !dry_run {
            let mut st = self.load_state()?;
            if let Some(pos) = st.timeline.iter().position(|&x| x == id) {
                st.head_index = Some(pos);
            } else {
                st.timeline.push(id);
                st.head_index = Some(st.timeline.len() - 1);
            }
            self.save_state(&st)?;
        }
        Ok((id, diff))
    }

    pub fn run_command(
        &self,
        cmd: &[String],
        rollback_on_fail: bool,
        label: Option<&str>,
    ) -> io::Result<(i32, u64, WorkspaceDiff, bool)> {
        if cmd.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty command"));
        }
        let msg = match label {
            Some(l) if !l.is_empty() => l.to_string(),
            _ => format!("pre-run: {}", cmd.join(" ")),
        };
        let pre = self.snap(&msg, None)?;
        let pre_snap = self.load_snapshot(pre.id)?;

        let status = Command::new(&cmd[0])
            .args(&cmd[1..])
            .current_dir(&self.root)
            .status()?;
        let code = status.code().unwrap_or(1);

        let live = self.scan_live_entries()?;
        let diff = Self::diff_entries(&pre_snap.entries, &live);
        let mut rolled_back = false;
        if code != 0 && rollback_on_fail {
            let _ = self.restore_snapshot_to_workspace(&pre_snap, false)?;
            rolled_back = true;
        }
        Ok((code, pre.id, diff, rolled_back))
    }

    pub fn list_history(&self) -> io::Result<(Option<u64>, Vec<SnapshotMeta>)> {
        let st = self.load_state()?;
        let head_id = st.head_index.and_then(|i| st.timeline.get(i).copied());
        let mut metas = Vec::new();
        for &id in &st.timeline {
            if let Ok(s) = self.load_snapshot(id) {
                metas.push(s.meta);
            }
        }
        Ok((head_id, metas))
    }

    pub fn gc(&self, keep: usize) -> io::Result<(usize, usize)> {
        let mut st = self.load_state()?;
        let keep = keep.max(1);
        let mut removed_snaps = 0usize;
        if st.timeline.len() > keep {
            let drop_count = st.timeline.len() - keep;
            let dropped: Vec<u64> = st.timeline.drain(..drop_count).collect();
            for id in dropped {
                let p = self.snapshots_dir().join(format!("{:06}.snap", id));
                if fs::remove_file(p).is_ok() {
                    removed_snaps += 1;
                }
            }
            if let Some(hi) = st.head_index {
                st.head_index = Some(hi.saturating_sub(drop_count));
            }
            let live_ids: BTreeSet<u64> = st.timeline.iter().copied().collect();
            st.tags.retain(|_, id| live_ids.contains(id));
            self.save_state(&st)?;
        }

        // Sweep unreferenced blobs
        let mut referenced = BTreeSet::new();
        for &id in &st.timeline {
            if let Ok(s) = self.load_snapshot(id) {
                for e in s.entries.values() {
                    if !e.hash.is_empty() {
                        referenced.insert(e.hash.clone());
                    }
                }
            }
        }
        let mut removed_blobs = 0usize;
        if let Ok(shards) = fs::read_dir(self.objects_dir()) {
            for shard in shards.flatten() {
                if let Ok(objs) = fs::read_dir(shard.path()) {
                    for obj in objs.flatten() {
                        let name = obj.file_name().to_string_lossy().into_owned();
                        if !referenced.contains(&name) && fs::remove_file(obj.path()).is_ok() {
                            removed_blobs += 1;
                        }
                    }
                }
            }
        }
        Ok((removed_snaps, removed_blobs))
    }
}

fn collect_parent_dirs(entries: &BTreeMap<String, FileEntry>) -> BTreeSet<String> {
    let mut dirs = BTreeSet::new();
    for (p, e) in entries {
        if e.kind == EntryKind::Dir {
            dirs.insert(p.clone());
        }
        let mut cur = Path::new(p);
        while let Some(parent) = cur.parent() {
            if parent.as_os_str().is_empty() {
                break;
            }
            dirs.insert(path_to_slash(parent));
            cur = parent;
        }
    }
    dirs
}

fn cleanup_empty_dirs(
    dir: &Path,
    rel_prefix: &Path,
    keep_dirs: &BTreeSet<String>,
    store: &Store,
) -> io::Result<()> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Ok(());
    };
    for item in rd.flatten() {
        let full = item.path();
        let Ok(m) = fs::symlink_metadata(&full) else {
            continue;
        };
        if !m.file_type().is_dir() {
            continue;
        }
        let rel_path = if rel_prefix.as_os_str().is_empty() {
            PathBuf::from(item.file_name())
        } else {
            rel_prefix.join(item.file_name())
        };
        let rel = path_to_slash(&rel_path);
        if store.should_skip_rel(&rel) {
            continue;
        }
        cleanup_empty_dirs(&full, &rel_path, keep_dirs, store)?;
        if !keep_dirs.contains(&rel) {
            if let Ok(mut inner) = fs::read_dir(&full) {
                if inner.next().is_none() {
                    let _ = fs::remove_dir(&full);
                }
            }
        }
    }
    Ok(())
}

fn load_ignore_rules(path: &Path) -> Vec<IgnoreRule> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (negated, rest) = match trimmed.strip_prefix('!') {
            Some(r) => (true, r.trim()),
            None => (false, trimmed),
        };
        if rest.is_empty() {
            continue;
        }
        let dir_only = rest.ends_with('/');
        let pattern = rest
            .trim_start_matches('/')
            .trim_end_matches('/')
            .to_string();
        if !pattern.is_empty() {
            rules.push(IgnoreRule {
                negated,
                dir_only,
                pattern,
            });
        }
    }
    rules
}

fn matches_ignore_rule(rel: &str, rule: &IgnoreRule) -> bool {
    let pat = rule.pattern.as_str();
    if rule.dir_only {
        return rel == pat || rel.starts_with(&format!("{}/", pat));
    }
    if pat.contains('/') {
        return glob_match(pat, rel) || rel.starts_with(&format!("{}/", pat));
    }
    let basename = rel.rsplit('/').next().unwrap_or(rel);
    glob_match(pat, basename) || glob_match(pat, rel) || rel.starts_with(&format!("{}/", pat))
}

fn glob_match(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_p: Option<usize> = None;
    let mut star_t = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn path_to_slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(unix)]
pub fn create_symlink(target: &str, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
pub fn create_symlink(target: &str, link: &Path) -> io::Result<()> {
    fs::write(link, target)
}
