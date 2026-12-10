//! Port of `accounts/keystore/file_cache.go`.

use crate::Error;
use std::collections::BTreeSet;
use std::fs;
use std::sync::Mutex;
use std::time::SystemTime;

/// Go `fileCache`: a cache of the keystore folder's files.
#[derive(Default)]
pub struct FileCache {
    inner: Mutex<FileCacheInner>,
}

#[derive(Default)]
struct FileCacheInner {
    /// Set of all files from the keystore folder
    all: BTreeSet<String>,
    /// Last time instance when a file was modified (None is Go's zero time)
    last_mod: Option<SystemTime>,
}

impl FileCache {
    /// Go `scan`: returns the (creates, deletes, updates) since the previous scan.
    pub fn scan(&self, key_dir: &str) -> Result<(BTreeSet<String>, BTreeSet<String>, BTreeSet<String>), Error> {
        let mut files: Vec<fs::DirEntry> = fs::read_dir(key_dir)
            .map_err(|e| Error::Other(format!("open {}: {}", key_dir, crate::error::go_io_error(&e))))?
            .filter_map(|e| e.ok())
            .collect();
        files.sort_by_key(|f| f.file_name());

        let mut inner = self.inner.lock().unwrap();
        let mut all = BTreeSet::new();
        let mut mods = BTreeSet::new();
        let mut new_last_mod: Option<SystemTime> = None;
        for fi in files {
            let path = format!("{}/{}", key_dir.trim_end_matches('/'), fi.file_name().to_string_lossy());
            let meta = match fi.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            if non_key_file(&fi.file_name().to_string_lossy(), &meta) {
                log::trace!("Ignoring file on account scan path={}", path);
                continue;
            }
            all.insert(path.clone());
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if inner.last_mod.map_or(true, |l| modified > l) {
                mods.insert(path);
            }
            if new_last_mod.map_or(true, |l| modified > l) {
                new_last_mod = Some(modified);
            }
        }
        let deletes: BTreeSet<String> = inner.all.difference(&all).cloned().collect(); // previous - current
        let creates: BTreeSet<String> = all.difference(&inner.all).cloned().collect(); // current - previous
        let updates: BTreeSet<String> = mods.difference(&creates).cloned().collect(); // modified - creates
        inner.all = all;
        inner.last_mod = new_last_mod;
        Ok((creates, deletes, updates))
    }
}

/// Go `nonKeyFile`: ignores editor backups, hidden files and directories/special files.
fn non_key_file(name: &str, meta: &fs::Metadata) -> bool {
    // Skip editor backups and UNIX-style hidden files.
    if name.ends_with('~') || name.starts_with('.') {
        return true;
    }
    // Skip misc special files, directories (yes, symlinks too).
    let ft = meta.file_type();
    !ft.is_file()
}
