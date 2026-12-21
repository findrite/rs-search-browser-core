//! Session events: numbered, buffered for replay, broadcast live.
//!
//! A client that reconnects passes the last number it saw and receives what
//! it missed (within the buffer), then live events: the pattern Server-Sent
//! Events' `Last-Event-ID` expects.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use findrite_research_core::state::SourceState;
use findrite_search::SearchEvent;
use findrite_web_extract::{CrawledPage, ExtractProgress};
use serde::Serialize;
use tokio::sync::broadcast;

use crate::jobs::JobInfo;
use crate::model::{now_ms, SessionStatus};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResearchEvent {
    Session {
        status: SessionStatus,
    },
    Source {
        source_id: String,
        url: String,
        state: SourceState,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        snapshot_id: Option<String>,
    },
    SourcesAdded {
        source_ids: Vec<String>,
    },
    Search {
        query_id: String,
        event: SearchEvent,
    },
    Extract {
        source_id: String,
        progress: ExtractProgress,
    },
    Crawl {
        job_id: String,
        page: CrawledPage,
    },
    Job {
        job: JobInfo,
    },
    Notice {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct Envelope {
    pub seq: u64,
    pub at_ms: u64,
    pub session_id: String,
    #[serde(flatten)]
    pub event: ResearchEvent,
}

struct Channel {
    next: u64,
    buffer: VecDeque<Envelope>,
    tx: broadcast::Sender<Envelope>,
}

pub struct EventHub {
    channels: Mutex<HashMap<String, Channel>>,
    capacity: usize,
}

impl EventHub {
    pub fn new(capacity: usize) -> Self {
        Self {
            channels: Mutex::new(HashMap::new()),
            capacity: capacity.max(16),
        }
    }

    pub fn emit(&self, session_id: &str, event: ResearchEvent) -> u64 {
        let mut channels = self.channels.lock().unwrap_or_else(|p| p.into_inner());
        let capacity = self.capacity;
        let channel = channels
            .entry(session_id.to_string())
            .or_insert_with(|| Channel {
                next: 1,
                buffer: VecDeque::new(),
                tx: broadcast::channel(capacity).0,
            });
        let envelope = Envelope {
            seq: channel.next,
            at_ms: now_ms(),
            session_id: session_id.to_string(),
            event,
        };
        channel.next += 1;
        if channel.buffer.len() >= capacity {
            channel.buffer.pop_front();
        }
        channel.buffer.push_back(envelope.clone());
        let _ = channel.tx.send(envelope);
        channel.next - 1
    }

    /// Events after `after` (all buffered ones when `None`) and a live feed.
    /// Taken under one lock, so nothing falls between replay and feed.
    pub fn subscribe(
        &self,
        session_id: &str,
        after: Option<u64>,
    ) -> (Vec<Envelope>, broadcast::Receiver<Envelope>) {
        let mut channels = self.channels.lock().unwrap_or_else(|p| p.into_inner());
        let capacity = self.capacity;
        let channel = channels
            .entry(session_id.to_string())
            .or_insert_with(|| Channel {
                next: 1,
                buffer: VecDeque::new(),
                tx: broadcast::channel(capacity).0,
            });
        let replay = channel
            .buffer
            .iter()
            .filter(|e| after.is_none_or(|a| e.seq > a))
            .cloned()
            .collect();
        (replay, channel.tx.subscribe())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn replay_then_live_without_gaps() {
        let hub = EventHub::new(100);
        for i in 0..3 {
            hub.emit(
                "s",
                ResearchEvent::Notice {
                    message: format!("n{i}"),
                },
            );
        }
        let (replay, mut live) = hub.subscribe("s", Some(1));
        assert_eq!(replay.iter().map(|e| e.seq).collect::<Vec<_>>(), [2, 3]);
        hub.emit(
            "s",
            ResearchEvent::Notice {
                message: "n3".into(),
            },
        );
        assert_eq!(live.recv().await.unwrap().seq, 4);
    }

    #[test]
    fn the_buffer_is_bounded() {
        let hub = EventHub::new(16);
        for i in 0..40 {
            hub.emit(
                "s",
                ResearchEvent::Notice {
                    message: format!("{i}"),
                },
            );
        }
        let (replay, _) = hub.subscribe("s", None);
        assert_eq!(replay.len(), 16);
        assert_eq!(replay[0].seq, 25);
    }
}
