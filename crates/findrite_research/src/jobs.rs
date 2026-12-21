//! Jobs: long-running work started by a request (search, extraction batch,
//! crawl), tracked so clients can follow and cancel it.

use std::collections::HashMap;
use std::sync::Mutex;

use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::model::{new_id, now_ms};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Search,
    Extract,
    Crawl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct JobInfo {
    pub id: String,
    pub session_id: String,
    pub kind: JobKind,
    pub status: JobStatus,
    pub started_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

struct Entry {
    info: JobInfo,
    cancel: CancellationToken,
}

#[derive(Default)]
pub struct Jobs {
    entries: Mutex<HashMap<String, Entry>>,
}

impl Jobs {
    pub fn start(&self, session_id: &str, kind: JobKind, cancel: CancellationToken) -> JobInfo {
        let info = JobInfo {
            id: new_id("job"),
            session_id: session_id.to_string(),
            kind,
            status: JobStatus::Running,
            started_ms: now_ms(),
            finished_ms: None,
            detail: None,
        };
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        // Keep the table small: drop finished jobs older than an hour.
        let cutoff = now_ms().saturating_sub(3_600_000);
        entries.retain(|_, e| e.info.finished_ms.is_none_or(|f| f > cutoff));
        entries.insert(
            info.id.clone(),
            Entry {
                info: info.clone(),
                cancel,
            },
        );
        info
    }

    pub fn finish(&self, id: &str, status: JobStatus, detail: Option<String>) -> Option<JobInfo> {
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries.get_mut(id)?;
        entry.info.status = status;
        entry.info.finished_ms = Some(now_ms());
        entry.info.detail = detail;
        Some(entry.info.clone())
    }

    pub fn get(&self, id: &str) -> Option<JobInfo> {
        self.entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .map(|e| e.info.clone())
    }

    pub fn cancel(&self, id: &str) -> bool {
        match self
            .entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
        {
            Some(e) if e.info.status == JobStatus::Running => {
                e.cancel.cancel();
                true
            }
            _ => false,
        }
    }

    pub fn for_session(&self, session_id: &str) -> Vec<JobInfo> {
        let mut jobs: Vec<JobInfo> = self
            .entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .filter(|e| e.info.session_id == session_id)
            .map(|e| e.info.clone())
            .collect();
        jobs.sort_by_key(|j| std::cmp::Reverse(j.started_ms));
        jobs
    }
}
