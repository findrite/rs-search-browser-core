//! Promotion of temporary research documents to permanent knowledge.
//!
//! [`KnowledgeSink`] is the contract a host's knowledge base implements.
//! [`LocalKnowledgeStore`] is a reference implementation on the local
//! filesystem: it copies each document (metadata, blocks, raw bytes and
//! Markdown) into its own directory, so saved items never depend on the
//! temporary cache and are never collected. It is a reference adapter, not
//! a production knowledge base.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use findrite_research_core::ids::sha256_hex;
use findrite_research_core::url::canonicalize;
use serde::{Deserialize, Serialize};

use crate::model::{new_id, now_ms, Snapshot};
use crate::store::valid_id;

/// One document saved as knowledge.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeItem {
    pub id: String,
    pub url: String,
    /// Canonical-URL key used to find other revisions.
    pub url_key: String,
    pub title: String,
    pub snapshot: Snapshot,
    pub session_id: String,
    pub saved_ms: u64,
    /// The previous saved revision of the same URL, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeSummary {
    pub id: String,
    pub url: String,
    pub title: String,
    pub snapshot_id: String,
    pub format: String,
    pub blocks: usize,
    pub saved_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum SaveOutcome {
    Saved {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        supersedes: Option<String>,
    },
    /// This exact snapshot is already saved.
    Duplicate { existing_id: String },
}

/// A request to save one document.
#[derive(Debug, Clone)]
pub struct SaveRequest {
    pub snapshot: Snapshot,
    pub raw: Vec<u8>,
    pub markdown: Option<String>,
    pub session_id: String,
    pub tags: Vec<String>,
    pub note: Option<String>,
}

pub trait KnowledgeSink: Send + Sync {
    fn id(&self) -> &'static str;
    fn save(&self, request: SaveRequest) -> Result<SaveOutcome, String>;
    fn list(&self) -> Result<Vec<KnowledgeSummary>, String>;
    fn get(&self, id: &str) -> Result<KnowledgeItem, String>;
    fn delete(&self, id: &str) -> Result<(), String>;
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Index {
    /// snapshot id → item id
    by_snapshot: std::collections::BTreeMap<String, String>,
    /// URL key → latest item id
    by_url: std::collections::BTreeMap<String, String>,
}

pub struct LocalKnowledgeStore {
    root: PathBuf,
    lock: Mutex<()>,
}

fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)
}

impl LocalKnowledgeStore {
    pub fn open(root: impl Into<PathBuf>) -> std::io::Result<Self> {
        let root = root.into();
        fs::create_dir_all(root.join("items"))?;
        fs::create_dir_all(root.join("content"))?;
        Ok(Self {
            root,
            lock: Mutex::new(()),
        })
    }

    fn index(&self) -> Index {
        fs::read(self.root.join("index.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save_index(&self, index: &Index) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(index).map_err(|e| e.to_string())?;
        write_atomic(&self.root.join("index.json"), &bytes).map_err(|e| e.to_string())
    }

    fn item_path(&self, id: &str) -> Result<PathBuf, String> {
        if !valid_id(id) {
            return Err(format!("invalid knowledge id {id}"));
        }
        Ok(self.root.join("items").join(format!("{id}.json")))
    }

    /// Reads the raw bytes saved with an item.
    pub fn raw(&self, item: &KnowledgeItem) -> Result<Vec<u8>, String> {
        fs::read(self.root.join("content").join(&item.snapshot.raw_blob)).map_err(|e| e.to_string())
    }
}

impl KnowledgeSink for LocalKnowledgeStore {
    fn id(&self) -> &'static str {
        "local-reference"
    }

    fn save(&self, request: SaveRequest) -> Result<SaveOutcome, String> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut index = self.index();
        if let Some(existing) = index.by_snapshot.get(&request.snapshot.id) {
            return Ok(SaveOutcome::Duplicate {
                existing_id: existing.clone(),
            });
        }
        let url_key = canonicalize(&request.snapshot.url)
            .map(|c| c.dedup_key)
            .unwrap_or_else(|_| request.snapshot.url.clone());
        let supersedes = index.by_url.get(&url_key).cloned();
        // Content copies, named by hash and checked.
        if sha256_hex(&request.raw) != request.snapshot.raw_blob {
            return Err("the raw bytes do not match the snapshot".into());
        }
        write_atomic(
            &self.root.join("content").join(&request.snapshot.raw_blob),
            &request.raw,
        )
        .map_err(|e| e.to_string())?;
        if let (Some(md), Some(hash)) = (&request.markdown, &request.snapshot.markdown_blob) {
            write_atomic(&self.root.join("content").join(hash), md.as_bytes())
                .map_err(|e| e.to_string())?;
        }
        let item = KnowledgeItem {
            id: new_id("kn"),
            url: request.snapshot.url.clone(),
            url_key: url_key.clone(),
            title: request
                .snapshot
                .metadata
                .title
                .clone()
                .unwrap_or_else(|| request.snapshot.url.clone()),
            snapshot: request.snapshot,
            session_id: request.session_id,
            saved_ms: now_ms(),
            supersedes: supersedes.clone(),
            tags: request.tags,
            note: request.note,
        };
        let bytes = serde_json::to_vec_pretty(&item).map_err(|e| e.to_string())?;
        write_atomic(&self.item_path(&item.id)?, &bytes).map_err(|e| e.to_string())?;
        index
            .by_snapshot
            .insert(item.snapshot.id.clone(), item.id.clone());
        index.by_url.insert(url_key, item.id.clone());
        self.save_index(&index)?;
        Ok(SaveOutcome::Saved {
            id: item.id,
            supersedes,
        })
    }

    fn list(&self) -> Result<Vec<KnowledgeSummary>, String> {
        let mut out = Vec::new();
        for entry in fs::read_dir(self.root.join("items"))
            .map_err(|e| e.to_string())?
            .flatten()
        {
            let Ok(bytes) = fs::read(entry.path()) else {
                continue;
            };
            let Ok(item) = serde_json::from_slice::<KnowledgeItem>(&bytes) else {
                continue;
            };
            out.push(KnowledgeSummary {
                id: item.id,
                url: item.url,
                title: item.title,
                snapshot_id: item.snapshot.id.clone(),
                format: item.snapshot.format.label(),
                blocks: item.snapshot.blocks.len(),
                saved_ms: item.saved_ms,
                supersedes: item.supersedes,
            });
        }
        out.sort_by_key(|s| std::cmp::Reverse(s.saved_ms));
        Ok(out)
    }

    fn get(&self, id: &str) -> Result<KnowledgeItem, String> {
        let bytes =
            fs::read(self.item_path(id)?).map_err(|_| format!("knowledge item {id} not found"))?;
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    }

    fn delete(&self, id: &str) -> Result<(), String> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let item = self.get(id)?;
        fs::remove_file(self.item_path(id)?).map_err(|e| e.to_string())?;
        let mut index = self.index();
        index.by_snapshot.retain(|_, v| v != id);
        if index
            .by_url
            .get(&item.url_key)
            .map(|v| v == id)
            .unwrap_or(false)
        {
            match item.supersedes {
                Some(prev) => {
                    index.by_url.insert(item.url_key.clone(), prev);
                }
                None => {
                    index.by_url.remove(&item.url_key);
                }
            }
        }
        self.save_index(&index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(id: &str, raw: &[u8]) -> Snapshot {
        let hash = sha256_hex(raw);
        serde_json::from_value(serde_json::json!({
            "id": id, "source_id": "src_1", "url": "https://www.example.org/page/", "captured_ms": 1,
            "format": {"type": "text", "mime": "text/plain"},
            "metadata": {"title": "Page"}, "blocks": [], "links": [],
            "report": {"engine": "text", "steps": [], "device_tier": "gb8", "completeness": {"status": "complete"}, "warnings": [], "total_ms": 0, "queued_ms": 0, "busy_fallback": false},
            "fetch": {"requested_url": "https://example.org/page", "final_url": "https://example.org/page", "status": 200, "bytes": raw.len(), "sha256": hash, "redirects": 0, "robots": "rules", "user_agent": "t", "elapsed_ms": 0, "waited_ms": 0},
            "raw_blob": hash,
        }))
        .unwrap()
    }

    fn request(id: &str, raw: &[u8]) -> SaveRequest {
        SaveRequest {
            snapshot: snapshot(id, raw),
            raw: raw.to_vec(),
            markdown: None,
            session_id: "ses_1".into(),
            tags: vec![],
            note: None,
        }
    }

    #[test]
    fn duplicates_revisions_and_deletion() {
        let root = std::env::temp_dir().join(format!("findrite-knowledge-{}", new_id("t")));
        let store = LocalKnowledgeStore::open(&root).unwrap();
        let SaveOutcome::Saved {
            id: first,
            supersedes: None,
        } = store.save(request("snap_a", b"v1")).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            store.save(request("snap_a", b"v1")).unwrap(),
            SaveOutcome::Duplicate {
                existing_id: first.clone()
            }
        );
        // A new revision of the same page (URL spelled differently) supersedes the first.
        let mut second = request("snap_b", b"v2");
        second.snapshot.url = "https://example.org/page".into();
        let SaveOutcome::Saved {
            id: second_id,
            supersedes,
        } = store.save(second).unwrap()
        else {
            panic!()
        };
        assert_eq!(supersedes.as_deref(), Some(first.as_str()));
        assert_eq!(store.raw(&store.get(&second_id).unwrap()).unwrap(), b"v2");
        // Bytes that do not match the snapshot are refused.
        let mut forged = request("snap_c", b"v3");
        forged.raw = b"other".to_vec();
        assert!(store.save(forged).is_err());
        // Deleting the latest makes the previous one current again.
        store.delete(&second_id).unwrap();
        let SaveOutcome::Saved { supersedes, .. } = store.save(request("snap_d", b"v4")).unwrap()
        else {
            panic!()
        };
        assert_eq!(supersedes.as_deref(), Some(first.as_str()));
        assert_eq!(store.list().unwrap().len(), 2);
        assert!(store.get("../escape").is_err());
        let _ = std::fs::remove_dir_all(root);
    }
}
