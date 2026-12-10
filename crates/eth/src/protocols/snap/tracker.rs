//! Port of `eth/protocols/snap/tracker.go`.

use quorum_p2p::tracker::Tracker;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// Go `requestTracker`: a singleton tracker for request times.
pub fn request_tracker() -> &'static Arc<Tracker> {
    static T: OnceLock<Arc<Tracker>> = OnceLock::new();
    T.get_or_init(|| Tracker::new(super::protocol::PROTOCOL_NAME, Duration::from_secs(60)))
}
