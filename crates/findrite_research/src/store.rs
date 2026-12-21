//! Storage for research: a trait and a filesystem implementation.
//!
//! Layout under the root:
//!
//! ```text
//! blobs/ab/abcdef…   content, named by SHA-256, written once, shared
//! snapshots/<id>.json  one extracted document: metadata, blocks, blob refs
//! sessions/<id>.json   one research session
//! tmp/                 staging for atomic writes
//! ```
//!
//! Every write goes to `tmp/`, is flushed to disk, then renamed into place,
//! so a crash leaves either the old file or the new one, never a torn one.
//! Large content lives in blobs, apart from the metadata that refers to it;
//! identical content is stored once.
//!
//! Garbage collection removes snapshots past the retention age, then the
//! oldest snapshots while the store is over its quota, then blobs no
//! snapshot refers to. Snapshots the caller marks protected (those of
//! active sessions) are never removed. Saved knowledge is kept elsewhere.

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use findrite_research_core::ids::sha256_hex;
use serde::{Deserialize, Serialize};

use crate::model::{Session, SessionSummary, Snapshot};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid id: {0}")]
    InvalidId(String),
    #[error("storage I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("stored data could not be read: {0}")]
    Corrupt(String),
}

pub type StoreResult<T> = Result<T, StoreError>;

/// How long temporary documents are kept and how much space they may use.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct RetentionPolicy {
    pub max_age_secs: u64,
    pub max_bytes: u64,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            max_age_secs: 7 * 24 * 3600,
            max_bytes: 1024 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct StoreUsage {
    pub blobs: u64,
    pub blob_bytes: u64,
    pub snapshots: u64,
    pub snapshot_bytes: u64,
    pub sessions: u64,
    pub session_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GcReport {
    pub expired_snapshots: usize,
    pub quota_snapshots: usize,
    pub blobs_removed: usize,
    pub bytes_freed: u64,
    pub protected_snapshots: usize,
    pub usage_after: StoreUsage,
}

/// Storage used by research sessions.
pub trait Store: Send + Sync {
    /// Stores bytes and returns their SHA-256. Stored once per content.
    fn put_blob(&self, bytes: &[u8]) -> StoreResult<String>;
    fn get_blob(&self, sha256: &str) -> StoreResult<Vec<u8>>;
    fn has_blob(&self, sha256: &str) -> bool;
    /// Stores a snapshot. Snapshots are immutable: storing an existing id
    /// keeps the stored one.
    fn put_snapshot(&self, snapshot: &Snapshot) -> StoreResult<()>;
    fn get_snapshot(&self, id: &str) -> StoreResult<Snapshot>;
    fn has_snapshot(&self, id: &str) -> bool;
    fn save_session(&self, session: &Session) -> StoreResult<()>;
    fn load_session(&self, id: &str) -> StoreResult<Session>;
    fn list_sessions(&self) -> StoreResult<Vec<SessionSummary>>;
    fn delete_session(&self, id: &str) -> StoreResult<()>;
    fn usage(&self) -> StoreResult<StoreUsage>;
    fn gc(&self, policy: &RetentionPolicy, protected: &HashSet<String>) -> StoreResult<GcReport>;
}

/// Ids are used as file names: only `[A-Za-z0-9_-]`, 1–96 characters.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub struct FsStore {
    root: PathBuf,
    counter: AtomicU64,
    /// Blobs younger than this are never collected (a write may be under way).
    blob_grace: Duration,
}

impl FsStore {
    pub fn open(root: impl Into<PathBuf>) -> StoreResult<Self> {
        let root = root.into();
        for dir in ["blobs", "snapshots", "sessions", "tmp"] {
            fs::create_dir_all(root.join(dir))?;
        }
        // Staging files left by a crash are incomplete by definition.
        if let Ok(entries) = fs::read_dir(root.join("tmp")) {
            for entry in entries.flatten() {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(Self {
            root,
            counter: AtomicU64::new(0),
            blob_grace: Duration::from_secs(600),
        })
    }

    /// Changes the grace period for new blobs (tests).
    pub fn with_blob_grace(mut self, grace: Duration) -> Self {
        self.blob_grace = grace;
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn blob_path(&self, hash: &str) -> PathBuf {
        self.root.join("blobs").join(&hash[..2]).join(hash)
    }

    fn json_path(&self, dir: &str, id: &str) -> StoreResult<PathBuf> {
        if !valid_id(id) {
            return Err(StoreError::InvalidId(id.to_string()));
        }
        Ok(self.root.join(dir).join(format!("{id}.json")))
    }

    /// Writes `bytes` to `path` through a flushed staging file and a rename.
    fn atomic_write(&self, path: &Path, bytes: &[u8]) -> StoreResult<()> {
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let staging = self
            .root
            .join("tmp")
            .join(format!("{}-{nanos}-{n}", std::process::id()));
        {
            let mut file = fs::File::create(&staging)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        if let Err(e) = fs::rename(&staging, path) {
            let _ = fs::remove_file(&staging);
            return Err(e.into());
        }
        if let Some(parent) = path.parent() {
            // Persist the rename itself (not supported on every platform).
            if let Ok(dir) = fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    }

    fn read_json<T: serde::de::DeserializeOwned>(&self, path: &Path, what: &str) -> StoreResult<T> {
        let bytes = fs::read(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => StoreError::NotFound(what.to_string()),
            _ => StoreError::Io(e),
        })?;
        serde_json::from_slice(&bytes).map_err(|e| StoreError::Corrupt(format!("{what}: {e}")))
    }

    fn dir_usage(&self, dir: &Path) -> (u64, u64) {
        let mut count = 0;
        let mut bytes = 0;
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            let Ok(entries) = fs::read_dir(&d) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(meta) = entry.metadata() else { continue };
                if meta.is_dir() {
                    stack.push(entry.path());
                } else {
                    count += 1;
                    bytes += meta.len();
                }
            }
        }
        (count, bytes)
    }

    fn snapshot_files(&self) -> Vec<(String, PathBuf, SystemTime, u64)> {
        let mut out = Vec::new();
        if let Ok(entries) = fs::read_dir(self.root.join("snapshots")) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(id) = path.file_stem().and_then(|s| s.to_str()).map(String::from) else {
                    continue;
                };
                let Ok(meta) = entry.metadata() else { continue };
                out.push((
                    id,
                    path,
                    meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    meta.len(),
                ));
            }
        }
        out
    }
}

impl Store for FsStore {
    fn put_blob(&self, bytes: &[u8]) -> StoreResult<String> {
        let hash = sha256_hex(bytes);
        let path = self.blob_path(&hash);
        if path.exists() {
            // Refresh the time so collection treats it as recently used.
            let _ = fs::File::options()
                .append(true)
                .open(&path)
                .and_then(|f| f.set_modified(SystemTime::now()));
            return Ok(hash);
        }
        self.atomic_write(&path, bytes)?;
        Ok(hash)
    }

    fn get_blob(&self, sha256: &str) -> StoreResult<Vec<u8>> {
        if !valid_hash(sha256) {
            return Err(StoreError::InvalidId(sha256.to_string()));
        }
        let bytes = fs::read(self.blob_path(sha256)).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => StoreError::NotFound(format!("blob {sha256}")),
            _ => StoreError::Io(e),
        })?;
        if sha256_hex(&bytes) != sha256 {
            return Err(StoreError::Corrupt(format!(
                "blob {sha256} does not match its hash"
            )));
        }
        Ok(bytes)
    }

    fn has_blob(&self, sha256: &str) -> bool {
        valid_hash(sha256) && self.blob_path(sha256).exists()
    }

    fn put_snapshot(&self, snapshot: &Snapshot) -> StoreResult<()> {
        let path = self.json_path("snapshots", &snapshot.id)?;
        if path.exists() {
            return Ok(());
        }
        let bytes = serde_json::to_vec(snapshot).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        self.atomic_write(&path, &bytes)
    }

    fn get_snapshot(&self, id: &str) -> StoreResult<Snapshot> {
        let path = self.json_path("snapshots", id)?;
        self.read_json(&path, &format!("snapshot {id}"))
    }

    fn has_snapshot(&self, id: &str) -> bool {
        self.json_path("snapshots", id)
            .map(|p| p.exists())
            .unwrap_or(false)
    }

    fn save_session(&self, session: &Session) -> StoreResult<()> {
        let path = self.json_path("sessions", &session.id)?;
        let bytes =
            serde_json::to_vec_pretty(session).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        self.atomic_write(&path, &bytes)
    }

    fn load_session(&self, id: &str) -> StoreResult<Session> {
        let path = self.json_path("sessions", id)?;
        self.read_json(&path, &format!("session {id}"))
    }

    fn list_sessions(&self) -> StoreResult<Vec<SessionSummary>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(self.root.join("sessions"))?.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            match self.read_json::<Session>(&path, "session") {
                Ok(session) => out.push(session.summary()),
                Err(e) => tracing::warn!("skipping unreadable session {}: {e}", path.display()),
            }
        }
        out.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
        Ok(out)
    }

    fn delete_session(&self, id: &str) -> StoreResult<()> {
        let path = self.json_path("sessions", id)?;
        fs::remove_file(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => StoreError::NotFound(format!("session {id}")),
            _ => StoreError::Io(e),
        })
    }

    fn usage(&self) -> StoreResult<StoreUsage> {
        let (blobs, blob_bytes) = self.dir_usage(&self.root.join("blobs"));
        let (snapshots, snapshot_bytes) = self.dir_usage(&self.root.join("snapshots"));
        let (sessions, session_bytes) = self.dir_usage(&self.root.join("sessions"));
        Ok(StoreUsage {
            blobs,
            blob_bytes,
            snapshots,
            snapshot_bytes,
            sessions,
            session_bytes,
            total_bytes: blob_bytes + snapshot_bytes + session_bytes,
        })
    }

    fn gc(&self, policy: &RetentionPolicy, protected: &HashSet<String>) -> StoreResult<GcReport> {
        let mut report = GcReport::default();
        let now = SystemTime::now();
        let max_age = Duration::from_secs(policy.max_age_secs);
        let mut snapshots = self.snapshot_files();
        report.protected_snapshots = snapshots
            .iter()
            .filter(|s| protected.contains(&s.0))
            .count();

        // 1. Past the retention age.
        snapshots.retain(|(id, path, modified, len)| {
            let expired = now
                .duration_since(*modified)
                .map(|age| age > max_age)
                .unwrap_or(false);
            if expired && !protected.contains(id) && fs::remove_file(path).is_ok() {
                report.expired_snapshots += 1;
                report.bytes_freed += len;
                return false;
            }
            true
        });

        // 2. Blobs referenced by the snapshots that remain.
        let referenced = |snapshots: &[(String, PathBuf, SystemTime, u64)]| -> HashSet<String> {
            let mut refs = HashSet::new();
            for (_, path, _, _) in snapshots {
                if let Ok(s) = self.read_json::<Snapshot>(path, "snapshot") {
                    refs.extend(s.blob_refs());
                }
            }
            refs
        };
        let sweep_blobs = |refs: &HashSet<String>, report: &mut GcReport| {
            let mut stack = vec![self.root.join("blobs")];
            while let Some(dir) = stack.pop() {
                let Ok(entries) = fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Ok(meta) = entry.metadata() else { continue };
                    if meta.is_dir() {
                        stack.push(path);
                        continue;
                    }
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let young = meta
                        .modified()
                        .ok()
                        .and_then(|m| now.duration_since(m).ok())
                        .map(|age| age < self.blob_grace)
                        .unwrap_or(true);
                    if !refs.contains(&name) && !young && fs::remove_file(&path).is_ok() {
                        report.blobs_removed += 1;
                        report.bytes_freed += meta.len();
                    }
                }
            }
        };
        sweep_blobs(&referenced(&snapshots), &mut report);

        // 3. Over quota: the oldest unprotected snapshots go first, each
        // with the blobs no remaining snapshot uses.
        let mut usage = self.usage()?;
        snapshots.sort_by_key(|s| s.2);
        while usage.total_bytes > policy.max_bytes {
            let Some(pos) = snapshots.iter().position(|s| !protected.contains(&s.0)) else {
                break;
            };
            let removed = snapshots.remove(pos);
            if fs::remove_file(&removed.1).is_ok() {
                report.quota_snapshots += 1;
                report.bytes_freed += removed.3;
            }
            sweep_blobs(&referenced(&snapshots), &mut report);
            usage = self.usage()?;
        }
        report.usage_after = usage;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Session, SessionLimits};

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "findrite-store-{name}-{}",
            crate::model::new_id("t")
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn snapshot(id: &str, blobs: &[String]) -> Snapshot {
        let json = serde_json::json!({
            "id": id, "source_id": "src_1", "url": "https://example.org/", "captured_ms": 1,
            "format": {"type": "text", "mime": "text/plain"},
            "metadata": {}, "blocks": [], "links": [],
            "report": {"engine": "text", "steps": [], "device_tier": "gb8", "completeness": {"status": "complete"}, "warnings": [], "total_ms": 0, "queued_ms": 0, "busy_fallback": false},
            "fetch": {"requested_url": "https://example.org/", "final_url": "https://example.org/", "status": 200, "content_type": "text/plain", "bytes": 1, "sha256": blobs[0], "redirects": 0, "robots": "rules", "user_agent": "t", "elapsed_ms": 0, "waited_ms": 0},
            "raw_blob": blobs[0],
        });
        serde_json::from_value(json).expect("snapshot fixture")
    }

    #[test]
    fn blobs_are_content_addressed_deduplicated_and_verified() {
        let root = temp_root("blobs");
        let store = FsStore::open(&root).unwrap();
        let a = store.put_blob(b"hello").unwrap();
        let b = store.put_blob(b"hello").unwrap();
        assert_eq!(a, b);
        assert_eq!(store.usage().unwrap().blobs, 1);
        assert_eq!(store.get_blob(&a).unwrap(), b"hello");
        // A corrupted blob is refused, not returned.
        fs::write(store.blob_path(&a), b"tampered").unwrap();
        assert!(store.get_blob(&a).is_err());
        // Path traversal in ids is refused.
        assert!(store.get_blob("../../etc/passwd").is_err());
        assert!(store.load_session("../x").is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn interrupted_writes_leave_no_partial_files() {
        let root = temp_root("atomic");
        {
            let store = FsStore::open(&root).unwrap();
            let s = Session::new("t", SessionLimits::default());
            store.save_session(&s).unwrap();
        }
        // Simulate a crash mid-write: a stray temporary file.
        fs::write(root.join("tmp").join("half-written"), b"{").unwrap();
        let store = FsStore::open(&root).unwrap();
        assert_eq!(fs::read_dir(root.join("tmp")).unwrap().count(), 0);
        assert_eq!(store.list_sessions().unwrap().len(), 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn gc_never_collects_protected_snapshots_and_honours_the_quota() {
        let root = temp_root("gc");
        let store = FsStore::open(&root)
            .unwrap()
            .with_blob_grace(Duration::ZERO);
        let big = vec![7u8; 200_000];
        let keep_blob = store.put_blob(&big).unwrap();
        let mut other = big.clone();
        other[0] = 8;
        let drop_blob = store.put_blob(&other).unwrap();
        store
            .put_snapshot(&snapshot("snap_keep", std::slice::from_ref(&keep_blob)))
            .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        store
            .put_snapshot(&snapshot("snap_drop", std::slice::from_ref(&drop_blob)))
            .unwrap();
        let orphan = store.put_blob(b"orphan").unwrap();

        let protected: HashSet<String> = ["snap_keep".to_string()].into();
        // Quota below one blob: everything unprotected goes, the protected one stays.
        let report = store
            .gc(
                &RetentionPolicy {
                    max_age_secs: 3600,
                    max_bytes: 1000,
                },
                &protected,
            )
            .unwrap();
        assert!(store.has_snapshot("snap_keep"));
        assert!(store.has_blob(&keep_blob));
        assert!(!store.has_snapshot("snap_drop"));
        assert!(!store.has_blob(&drop_blob));
        assert!(!store.has_blob(&orphan));
        assert_eq!(report.quota_snapshots, 1);
        assert_eq!(report.protected_snapshots, 1);

        // Expiry: age zero expires everything unprotected, nothing protected.
        let report = store
            .gc(
                &RetentionPolicy {
                    max_age_secs: 0,
                    max_bytes: u64::MAX,
                },
                &protected,
            )
            .unwrap();
        assert_eq!(report.expired_snapshots, 0);
        assert!(store.has_snapshot("snap_keep"));
        std::thread::sleep(Duration::from_millis(1100));
        let report = store
            .gc(
                &RetentionPolicy {
                    max_age_secs: 0,
                    max_bytes: u64::MAX,
                },
                &HashSet::new(),
            )
            .unwrap();
        assert_eq!(report.expired_snapshots, 1);
        assert!(!store.has_blob(&keep_blob));
        let _ = fs::remove_dir_all(root);
    }
}
