use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::cow::{apply_mode, cow_copy_file, file_mode, CloneStrategy};
use crate::engine::{create_symlink, path_to_slash, EntryKind, Store, WorkspaceDiff};

#[derive(Debug, Clone)]
pub struct ForkInfo {
    pub name: String,
    pub path: PathBuf,
    pub files_cloned: usize,
    pub strategy: String,
}

pub fn validate_fork_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "fork name must be 1-64 chars of [a-zA-Z0-9_-]",
        ));
    }
    Ok(())
}

pub fn fork_create(store: &Store, name: &str, custom_dir: Option<&Path>) -> io::Result<ForkInfo> {
    validate_fork_name(name)?;
    store.init()?;
    let dest = match custom_dir {
        Some(p) => p.to_path_buf(),
        None => store.forks_dir().join(name),
    };
    if dest.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("fork already exists: {}", dest.display()),
        ));
    }
    fs::create_dir_all(&dest)?;

    let mut files_cloned = 0usize;
    let mut primary = CloneStrategy::ByteCopy;
    let mut saw_file = false;
    clone_tree(
        store,
        &store.root,
        Path::new(""),
        &dest,
        &mut files_cloned,
        &mut primary,
        &mut saw_file,
    )?;

    Ok(ForkInfo {
        name: name.to_string(),
        path: dest,
        files_cloned,
        strategy: if saw_file {
            primary.as_str().to_string()
        } else {
            "empty".to_string()
        },
    })
}

fn clone_tree(
    store: &Store,
    src_dir: &Path,
    rel_prefix: &Path,
    dst_root: &Path,
    files_cloned: &mut usize,
    primary: &mut CloneStrategy,
    saw_file: &mut bool,
) -> io::Result<()> {
    let mut children: Vec<PathBuf> = Vec::new();
    for item in fs::read_dir(src_dir)? {
        children.push(item?.path());
    }
    children.sort();
    for full in children {
        let Some(fname) = full.file_name() else {
            continue;
        };
        let rel_path = if rel_prefix.as_os_str().is_empty() {
            PathBuf::from(fname)
        } else {
            rel_prefix.join(fname)
        };
        let rel = path_to_slash(&rel_path);
        if store.should_skip_rel(&rel) {
            continue;
        }
        let dst = dst_root.join(&rel_path);
        let sym = fs::symlink_metadata(&full)?;
        let ft = sym.file_type();
        if ft.is_symlink() {
            let target = fs::read_link(&full)?;
            create_symlink(&target.to_string_lossy(), &dst)?;
            *files_cloned += 1;
        } else if ft.is_dir() {
            fs::create_dir_all(&dst)?;
            apply_mode(&dst, file_mode(&sym));
            clone_tree(
                store,
                &full,
                &rel_path,
                dst_root,
                files_cloned,
                primary,
                saw_file,
            )?;
        } else if ft.is_file() {
            // Mutable fork target: use APFS clonefile / Linux FICLONE / byte-copy (never hardlink mutable files)
            let strat = cow_copy_file(&full, &dst, false)?;
            apply_mode(&dst, file_mode(&sym));
            if !*saw_file {
                *primary = strat;
                *saw_file = true;
            }
            *files_cloned += 1;
        }
    }
    Ok(())
}

pub fn fork_list(store: &Store) -> io::Result<Vec<(String, PathBuf)>> {
    let dir = store.forks_dir();
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        if item.file_type()?.is_dir() {
            out.push((item.file_name().to_string_lossy().into_owned(), item.path()));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

pub fn fork_diff(store: &Store, name: &str) -> io::Result<WorkspaceDiff> {
    validate_fork_name(name)?;
    let fpath = store.forks_dir().join(name);
    if !fpath.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("fork not found: {}", name),
        ));
    }
    let live = store.scan_live_entries()?;
    let forked = store.scan_dir_entries(&fpath)?;
    Ok(Store::diff_entries(&live, &forked))
}

pub fn fork_apply(store: &Store, name: &str) -> io::Result<(u64, WorkspaceDiff)> {
    validate_fork_name(name)?;
    let fpath = store.forks_dir().join(name);
    if !fpath.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("fork not found: {}", name),
        ));
    }
    // Always snapshot workspace before applying a fork for instant rollback
    let pre = store.snap(&format!("pre-fork-apply: {}", name), None)?;
    let live = store.scan_live_entries()?;
    let forked = store.scan_dir_entries(&fpath)?;
    let diff = Store::diff_entries(&live, &forked);

    for rel in &diff.deleted {
        let target = store.root.join(rel);
        if let Ok(m) = fs::symlink_metadata(&target) {
            if m.file_type().is_dir() {
                let _ = fs::remove_dir_all(&target);
            } else {
                let _ = fs::remove_file(&target);
            }
        }
    }

    for rel in diff.added.iter().chain(diff.modified.iter()) {
        let Some(entry) = forked.get(rel) else {
            continue;
        };
        let src = fpath.join(rel);
        let dst = store.root.join(rel);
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
                cow_copy_file(&src, &dst, false)?;
                apply_mode(&dst, entry.mode);
            }
        }
    }
    Ok((pre.id, diff))
}

pub fn fork_clean(store: &Store, name: Option<&str>) -> io::Result<usize> {
    let dir = store.forks_dir();
    if !dir.exists() {
        return Ok(0);
    }
    if let Some(n) = name {
        validate_fork_name(n)?;
        let p = dir.join(n);
        if p.exists() {
            fs::remove_dir_all(p)?;
            return Ok(1);
        }
        return Ok(0);
    }
    let mut removed = 0usize;
    for item in fs::read_dir(dir)? {
        let item = item?;
        if item.file_type()?.is_dir() {
            fs::remove_dir_all(item.path())?;
            removed += 1;
        }
    }
    Ok(removed)
}
