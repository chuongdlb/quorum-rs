//! Port of etcd `snap` (v3.3.13): the snapshotter of raft snapshots.
//!
//! A snapshot file is named `%016x-%016x.snap` (term, index) and holds a `snappb.snapshot`
//! `{crc32c(data), data}` where `data` is the marshalled `raftpb.Snapshot`.

use crate::crc32c;
use crate::fileutil;
use crate::pb::{self, SnapFile, Snapshot};
use std::io;
use std::path::{Path, PathBuf};

const SNAP_SUFFIX: &str = ".snap";

#[derive(Debug)]
pub enum SnapError {
    NoSnapshot,
    EmptySnapshot,
    CrcMismatch,
    Io(io::Error),
    Pb(pb::PbError),
}

impl std::fmt::Display for SnapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SnapError::NoSnapshot => write!(f, "snap: no available snapshot"),
            SnapError::EmptySnapshot => write!(f, "snap: empty snapshot"),
            SnapError::CrcMismatch => write!(f, "snap: crc mismatch"),
            SnapError::Io(e) => write!(f, "{}", e),
            SnapError::Pb(e) => write!(f, "{}", e),
        }
    }
}

impl std::error::Error for SnapError {}

impl From<io::Error> for SnapError {
    fn from(e: io::Error) -> SnapError {
        SnapError::Io(e)
    }
}

impl From<pb::PbError> for SnapError {
    fn from(e: pb::PbError) -> SnapError {
        SnapError::Pb(e)
    }
}

pub type Result<T> = std::result::Result<T, SnapError>;

/// `raft.IsEmptySnap`
pub fn is_empty_snap(sp: &Snapshot) -> bool {
    sp.metadata.index == 0
}

pub struct Snapshotter {
    dir: PathBuf,
}

impl Snapshotter {
    pub fn new(dir: &Path) -> Snapshotter {
        Snapshotter { dir: dir.to_path_buf() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `SaveSnap`: empty snapshots are not saved.
    pub fn save_snap(&self, snapshot: &Snapshot) -> Result<()> {
        if is_empty_snap(snapshot) {
            return Ok(());
        }
        self.save(snapshot)
    }

    fn save(&self, snapshot: &Snapshot) -> Result<()> {
        let fname = format!("{:016x}-{:016x}{}", snapshot.metadata.term, snapshot.metadata.index, SNAP_SUFFIX);
        let b = snapshot.marshal();
        let crc = crc32c::update(0, &b);
        let d = SnapFile { crc, data: Some(b), ..Default::default() }.marshal();
        let path = self.dir.join(&fname);
        if let Err(e) = fileutil::write_and_sync_file(&path, &d, 0o666) {
            if std::fs::remove_file(&path).is_err() {
                log::error!("failed to remove broken snapshot file {}", path.display());
            }
            return Err(e.into());
        }
        Ok(())
    }

    /// `Load`: the newest readable snapshot; unreadable files are renamed `.broken`.
    pub fn load(&self) -> Result<Snapshot> {
        let names = self.snap_names()?;
        for name in &names {
            if let Ok(s) = load_snap(&self.dir, name) {
                return Ok(s);
            }
        }
        Err(SnapError::NoSnapshot)
    }

    fn snap_names(&self) -> Result<Vec<String>> {
        let names = fileutil::read_dir(&self.dir)?;
        let mut snaps: Vec<String> = Vec::new();
        for n in names {
            if n.ends_with(SNAP_SUFFIX) {
                snaps.push(n);
            } else if n != "db" {
                log::warn!("skipped unexpected non snapshot file {}", n);
            }
        }
        if snaps.is_empty() {
            return Err(SnapError::NoSnapshot);
        }
        snaps.sort();
        snaps.reverse();
        Ok(snaps)
    }
}

fn load_snap(dir: &Path, name: &str) -> Result<Snapshot> {
    let fpath = dir.join(name);
    let r = read(&fpath);
    if r.is_err() {
        let mut broken = fpath.clone().into_os_string();
        broken.push(".broken");
        if let Err(e) = std::fs::rename(&fpath, PathBuf::from(&broken)) {
            log::warn!("cannot rename broken snapshot file {} to {:?}: {}", fpath.display(), broken, e);
        }
    }
    r
}

/// `snap.Read`
pub fn read(snapname: &Path) -> Result<Snapshot> {
    let b = std::fs::read(snapname).map_err(|e| {
        log::error!("cannot read file {}: {}", snapname.display(), e);
        e
    })?;
    if b.is_empty() {
        log::error!("unexpected empty snapshot");
        return Err(SnapError::EmptySnapshot);
    }
    let serialized = SnapFile::unmarshal(&b).map_err(|e| {
        log::error!("corrupted snapshot file {}: {}", snapname.display(), e);
        e
    })?;
    let data = serialized.data.unwrap_or_default();
    if data.is_empty() || serialized.crc == 0 {
        log::error!("unexpected empty snapshot");
        return Err(SnapError::EmptySnapshot);
    }
    let crc = crc32c::update(0, &data);
    if crc != serialized.crc {
        log::error!("corrupted snapshot file {}: crc mismatch", snapname.display());
        return Err(SnapError::CrcMismatch);
    }
    Ok(Snapshot::unmarshal(&data).map_err(|e| {
        log::error!("corrupted snapshot file {}: {}", snapname.display(), e);
        e
    })?)
}
