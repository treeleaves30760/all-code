//! How the folder is read: capped, plain files only, never through a
//! symlink.

use std::fs;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::config::atomic_write;

use super::MAX_ENTRIES;
use super::names::is_slug;

/// The child names of `dir` that are slugs, sorted and capped. With
/// `dirs_only`, plain directories only - never a symlink to one.
pub(super) fn slugs(dir: &Path, dirs_only: bool) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            !dirs_only
                || entry
                    .file_type()
                    .map(|kind| kind.is_dir() && !kind.is_symlink())
                    .unwrap_or(false)
        })
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_slug(name))
        .collect();
    names.sort();
    names.truncate(MAX_ENTRIES);
    names
}

pub(super) fn is_plain_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_file())
        .unwrap_or(false)
}

/// Reads a file of at most `cap` bytes as UTF-8. `Ok(None)` when it does not
/// exist; an error for a symlink, a directory, an oversized or non-UTF-8 file.
pub(super) fn read_capped(path: &Path, cap: u64) -> Result<Option<String>> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => bail!("{name} could not be read"),
    };
    if meta.file_type().is_symlink() {
        bail!("{name} is a symlink; mods and themes must be plain files");
    }
    if !meta.is_file() {
        bail!("{name} is not a file");
    }
    if meta.len() > cap {
        bail!("{name} is larger than {} KiB", cap / 1024);
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    fs::File::open(path)
        .and_then(|file| file.take(cap + 1).read_to_end(&mut bytes))
        .map_err(|_| anyhow::anyhow!("{name} could not be read"))?;
    let text = String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("{name} is not UTF-8"))?;
    Ok(Some(text))
}

pub(super) fn write_if_changed(path: &Path, contents: &str) -> Result<()> {
    if fs::read(path).ok().as_deref() == Some(contents.as_bytes()) {
        return Ok(());
    }
    atomic_write(path, contents.as_bytes(), false)
        .with_context(|| format!("failed to write {}", path.display()))
}

/// The ids of `<id>.json` files in `dir`, sorted and capped.
pub(super) fn json_ids(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter_map(|name| name.strip_suffix(".json").map(str::to_owned))
        .filter(|id| is_slug(id))
        .collect();
    ids.sort();
    ids.truncate(MAX_ENTRIES);
    ids
}
