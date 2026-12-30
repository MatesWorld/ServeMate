//! How the parts of ServeMate say that something a client shows has
//! changed: a download moved on, a model was chosen, a device was added. The
//! status stream (`GET /v1/events`) and the server's door (`network.rs`)
//! follow it.

use tokio::sync::watch;

/// One per server, shared by its parts. A copy tells the same followers.
#[derive(Clone, Default)]
pub struct Changes(watch::Sender<()>);

impl Changes {
    /// Says that something changed. It names nothing: a follower looks again.
    pub fn tell(&self) {
        self.0.send_replace(());
    }

    /// A follower, which wakes once however often it was told while busy.
    pub fn follow(&self) -> watch::Receiver<()> {
        self.0.subscribe()
    }
}
