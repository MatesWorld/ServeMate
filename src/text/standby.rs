//! A session opened while someone speaks. It belongs to one matching
//! request, even if that request arrives before the session finishes opening.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const LIFETIME: Duration = Duration::from_secs(600);

struct Waiting<K, V> {
    key: K,
    recording: bool,
    ready: oneshot::Receiver<V>,
    created: Instant,
    used: Instant,
}

pub(super) struct Standby<K, V>(Arc<Mutex<Option<Waiting<K, V>>>>);

impl<K: Eq + Send + 'static, V: Send + 'static> Standby<K, V> {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }

    /// A prediction may replace a different prediction, but never a
    /// preparation reserved by a recording already underway.
    pub fn prepare(
        &self,
        key: K,
        recording: bool,
        open: impl Future<Output = Option<V>> + Send + 'static,
    ) {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let created = Instant::now();
        if let Some(waiting) = slot.as_mut() {
            if waiting.recording && !recording {
                return;
            }
            if waiting.key == key {
                waiting.recording |= recording;
                waiting.used = created;
                return;
            }
        }
        let (mut send, ready) = oneshot::channel();
        *slot = Some(Waiting {
            key,
            recording,
            ready,
            created,
            used: created,
        });
        let weak = Arc::downgrade(&self.0);
        tokio::spawn(async move {
            let value = tokio::select! {
                biased;
                _ = send.closed() => return,
                value = open => value,
            };
            let Some(value) = value else {
                if let Some(slot) = weak.upgrade() {
                    slot.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take_if(|w| w.created == created);
                }
                return;
            };
            if send.send(value).is_err() {
                return;
            }
            let mut remaining = LIFETIME;
            loop {
                tokio::time::sleep(remaining).await;
                let Some(slot) = weak.upgrade() else { return };
                let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
                let Some(waiting) = slot.as_ref().filter(|w| w.created == created) else {
                    return;
                };
                remaining = LIFETIME.saturating_sub(waiting.used.elapsed());
                if remaining.is_zero() {
                    *slot = None;
                    return;
                }
            }
        });
    }

    pub async fn take(&self, key: &K) -> Option<V> {
        let waiting = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_if(|w| &w.key == key)?;
        waiting.ready.await.ok()
    }

    pub fn clear(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_matching_request_gets_the_session_even_when_it_is_still_opening() {
        let slot = Standby::new();
        slot.prepare("chat", true, async { Some(1) });
        slot.prepare("chat", true, async { Some(2) });
        slot.prepare("email", false, async { Some(3) });
        assert_eq!(slot.take(&"email").await, None);
        assert_eq!(slot.take(&"chat").await, Some(1));
        assert_eq!(slot.take(&"chat").await, None);
    }

    #[tokio::test]
    async fn switching_to_audio_replaces_a_text_guess_but_not_an_active_recording() {
        let slot = Standby::new();
        slot.prepare("text", false, async { Some(1) });
        assert_eq!(slot.take(&"audio").await, None);
        slot.prepare("audio", false, async { Some(2) });
        assert_eq!(slot.take(&"audio").await, Some(2));

        slot.prepare("text", false, async { Some(3) });
        slot.prepare("text", true, async { Some(4) });
        slot.prepare("audio", false, async { Some(5) });
        assert_eq!(slot.take(&"text").await, Some(3));
    }

    #[tokio::test]
    async fn a_new_recording_replaces_a_guess_and_sign_out_discards_it() {
        let slot = Standby::new();
        slot.prepare("chat", false, std::future::pending());
        slot.prepare("email", true, async { Some(1) });
        assert_eq!(slot.take(&"chat").await, None);
        assert_eq!(slot.take(&"email").await, Some(1));
        slot.prepare("email", true, async { Some(2) });
        slot.clear();
        assert_eq!(slot.take(&"email").await, None);
    }

    #[tokio::test]
    async fn a_failed_preparation_allows_a_fresh_attempt() {
        let slot = Standby::new();
        let (failed, finished) = oneshot::channel();
        slot.prepare(1, true, async move {
            failed.send(()).unwrap();
            None
        });
        // On this single-threaded runtime the failed task runs to completion
        // before we resume. Taking the slot here would hide a stale entry.
        finished.await.unwrap();
        slot.prepare(1, true, async { Some(2) });
        assert_eq!(slot.take(&1).await, Some(2));
    }
}
