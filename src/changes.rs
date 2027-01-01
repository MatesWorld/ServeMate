//! How the parts of ServeMate say that something a client shows has
//! changed: a download moved on, a model was chosen, a device was added. The
//! status stream (`GET /v1/events`) and the server's door (`network.rs`)
//! follow it.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::sync::watch;

/// One per server, shared by its parts. A copy tells the same followers.
#[derive(Clone, Default)]
pub struct Changes {
    told: watch::Sender<()>,
    working: Arc<AtomicUsize>,
}

impl Changes {
    /// Says that something changed. It names nothing: a follower looks again.
    pub fn tell(&self) {
        self.told.send_replace(());
    }

    /// A follower, which wakes once however often it was told while busy.
    pub fn follow(&self) -> watch::Receiver<()> {
        self.told.subscribe()
    }

    /// Marks an import or a sign-in, which a restart would cut off, as
    /// running until the returned guard is dropped.
    pub fn work(&self) -> Working {
        self.working.fetch_add(1, Ordering::SeqCst);
        self.tell();
        Working(self.clone())
    }

    /// Whether an import or a sign-in runs.
    pub fn working(&self) -> bool {
        self.working.load(Ordering::SeqCst) > 0
    }
}

/// See [`Changes::work`].
pub struct Working(Changes);

impl Drop for Working {
    fn drop(&mut self) {
        self.0.working.fetch_sub(1, Ordering::SeqCst);
        self.0.tell();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_counts_until_the_last_of_it_ends_and_each_change_is_told() {
        let changes = Changes::default();
        let mut told = changes.follow();
        assert!(!changes.working());
        let (one, two) = (changes.work(), changes.clone().work());
        assert!(changes.working() && told.has_changed().unwrap());
        drop(one);
        assert!(changes.working());
        told.mark_unchanged();
        drop(two);
        assert!(!changes.working() && told.has_changed().unwrap());
    }
}
