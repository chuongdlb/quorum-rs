//! Port of `eth/downloader/metrics.go`.

use quorum_metrics::{new_registered_counter, new_registered_meter, new_registered_timer, Counter, Meter, Timer};
use std::sync::{Arc, OnceLock};

pub struct Metrics {
    pub header_in: Arc<dyn Meter>,
    pub header_req: Arc<dyn Timer>,
    pub header_drop: Arc<dyn Meter>,
    pub header_timeout: Arc<dyn Meter>,
    pub body_in: Arc<dyn Meter>,
    pub body_req: Arc<dyn Timer>,
    pub body_drop: Arc<dyn Meter>,
    pub body_timeout: Arc<dyn Meter>,
    pub receipt_in: Arc<dyn Meter>,
    pub receipt_req: Arc<dyn Timer>,
    pub receipt_drop: Arc<dyn Meter>,
    pub receipt_timeout: Arc<dyn Meter>,
    pub state_in: Arc<dyn Meter>,
    pub state_drop: Arc<dyn Meter>,
    pub throttle: Arc<dyn Counter>,
}

/// The downloader's metrics (registered once, lazily).
pub fn metrics() -> &'static Metrics {
    static M: OnceLock<Metrics> = OnceLock::new();
    M.get_or_init(|| Metrics {
        header_in: new_registered_meter("eth/downloader/headers/in", None),
        header_req: new_registered_timer("eth/downloader/headers/req", None),
        header_drop: new_registered_meter("eth/downloader/headers/drop", None),
        header_timeout: new_registered_meter("eth/downloader/headers/timeout", None),
        body_in: new_registered_meter("eth/downloader/bodies/in", None),
        body_req: new_registered_timer("eth/downloader/bodies/req", None),
        body_drop: new_registered_meter("eth/downloader/bodies/drop", None),
        body_timeout: new_registered_meter("eth/downloader/bodies/timeout", None),
        receipt_in: new_registered_meter("eth/downloader/receipts/in", None),
        receipt_req: new_registered_timer("eth/downloader/receipts/req", None),
        receipt_drop: new_registered_meter("eth/downloader/receipts/drop", None),
        receipt_timeout: new_registered_meter("eth/downloader/receipts/timeout", None),
        state_in: new_registered_meter("eth/downloader/states/in", None),
        state_drop: new_registered_meter("eth/downloader/states/drop", None),
        throttle: new_registered_counter("eth/downloader/throttle", None),
    })
}
