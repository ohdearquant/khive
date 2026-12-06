//! Small FIFO of structurally validated deterministic provider responses.

use std::collections::VecDeque;
use std::time::Duration;

use tokio::time::Instant;

use crate::ExpansionLimits;

struct Entry {
    fingerprint: String,
    query: String,
    generated: Vec<String>,
    bytes: usize,
    expires: Instant,
}

#[derive(Default)]
pub(super) struct ExpansionCache {
    entries: VecDeque<Entry>,
    bytes: usize,
}

impl ExpansionCache {
    pub(super) fn get(
        &mut self,
        fingerprint: &str,
        query: &str,
        now: Instant,
    ) -> Option<Vec<String>> {
        self.expire(now);
        self.entries
            .iter()
            .find(|entry| entry.fingerprint == fingerprint && entry.query == query)
            .map(|entry| entry.generated.clone())
    }

    pub(super) fn insert(
        &mut self,
        fingerprint: String,
        query: String,
        generated: Vec<String>,
        limits: &ExpansionLimits,
        now: Instant,
    ) {
        if limits.cache_entries == 0 {
            return;
        }
        let Some(expires) = now.checked_add(Duration::from_secs(limits.cache_ttl_seconds)) else {
            return;
        };
        let Ok(serialized) = serde_json::to_vec(&(&fingerprint, &query, &generated)) else {
            return;
        };
        let bytes = serialized.len();
        if bytes > limits.cache_bytes {
            return;
        }
        self.expire(now);
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.fingerprint == fingerprint && entry.query == query)
        {
            if let Some(entry) = self.entries.remove(index) {
                self.bytes -= entry.bytes;
            }
        }
        while self.entries.len() >= limits.cache_entries || self.bytes > limits.cache_bytes - bytes
        {
            let Some(entry) = self.entries.pop_front() else {
                return;
            };
            self.bytes -= entry.bytes;
        }
        self.entries.push_back(Entry {
            fingerprint,
            query,
            generated,
            bytes,
            expires,
        });
        self.bytes += bytes;
    }

    fn expire(&mut self, now: Instant) {
        self.entries.retain(|entry| {
            if entry.expires <= now {
                self.bytes -= entry.bytes;
                false
            } else {
                true
            }
        });
    }
}
