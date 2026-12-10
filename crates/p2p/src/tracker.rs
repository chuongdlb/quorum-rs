//! Port of `p2p/tracker/tracker.go`: a pending network request tracker that measures how long a
//! remote peer takes to respond. Everything is gated by [`metrics::enabled`], like Go's
//! `metrics.Enabled`.

use crate::metrics;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The prefix of the per-packet request tracking.
const TRACKED_GAUGE_NAME: &str = "p2p/tracked";
/// The prefix of the per-packet request expirations.
const LOST_METER_NAME: &str = "p2p/lost";
/// The prefix of the per-packet stale responses.
const STALE_METER_NAME: &str = "p2p/stale";
/// The prefix of the per-packet (req only) waiting time histograms.
const WAIT_HIST_NAME: &str = "p2p/wait";

/// A huge number to act as a failsafe on the number of pending requests the node will track.
/// It should never be hit unless an attacker figures out a way to spin requests.
const MAX_TRACKED_PACKETS: usize = 100000;

/// Go `request`: tracks sent network requests which have not yet received a response.
struct Request {
    peer: String,
    version: u32, // Protocol version

    req_code: u64, // Protocol message code of the request
    res_code: u64, // Protocol message code of the expected response

    time: Instant, // Timestamp when the request was made
    expire: u64,   // Expiration marker (sequence number in the expiry order) to untrack it
}

struct State {
    pending: HashMap<u64, Request>, // Currently pending requests
    expire: BTreeMap<u64, u64>,     // Expiration order: marker -> request id
    next_marker: u64,
    wake: Option<tokio::task::JoinHandle<()>>, // Timer tracking the expiration of the next item
}

/// Go `Tracker`: a pending network request tracker to measure how much time it takes a remote
/// peer to respond.
pub struct Tracker {
    protocol: String,  // Protocol capability identifier for the metrics
    timeout: Duration, // Global timeout after which to drop a tracked packet
    state: Mutex<State>,
}

fn name(prefix: &str, protocol: &str, version: u32, code: u64) -> String {
    // Go: fmt.Sprintf("%s/%s/%d/%#02x", ...)
    format!("{prefix}/{protocol}/{version}/{code:#x}")
}

impl Tracker {
    /// Go `New`: creates a new network request tracker to monitor how much time it takes to
    /// fill certain requests and how individual peers perform.
    pub fn new(protocol: &str, timeout: Duration) -> Arc<Tracker> {
        Arc::new(Tracker {
            protocol: protocol.to_string(),
            timeout,
            state: Mutex::new(State { pending: HashMap::new(), expire: BTreeMap::new(), next_marker: 0, wake: None }),
        })
    }

    /// Go `Track`: adds a network request to the tracker to wait for a response to arrive or
    /// until the request it cancelled or times out. Must be called within a tokio runtime (the
    /// expiry timer is a task).
    pub fn track(self: &Arc<Self>, peer: &str, version: u32, req_code: u64, res_code: u64, id: u64) {
        if !metrics::enabled() {
            return;
        }
        let mut st = self.state.lock().unwrap();

        // If there's a duplicate request, we've just random-collided (or more probably, we
        // have a bug), report it. We could also add a metric, but we're not really expecting
        // ourselves to be buggy, so a noisy warning should be enough.
        if st.pending.contains_key(&id) {
            crate::log::error_v(
                "Network request id collision",
                &[("protocol", self.protocol.clone().into()), ("version", version.to_string().into()), ("code", req_code.to_string().into()), ("id", id.to_string().into())],
            );
            return;
        }
        // If we have too many pending requests, bail out instead of leaking memory
        let pending = st.pending.len();
        if pending >= MAX_TRACKED_PACKETS {
            crate::log::error_v(
                "Request tracker exceeded allowance",
                &[
                    ("pending", pending.to_string().into()),
                    ("peer", peer.to_string().into()),
                    ("protocol", self.protocol.clone().into()),
                    ("version", version.to_string().into()),
                    ("code", req_code.to_string().into()),
                ],
            );
            return;
        }
        // Id doesn't exist yet, start tracking it
        let marker = st.next_marker;
        st.next_marker += 1;
        st.expire.insert(marker, id);
        st.pending.insert(id, Request { peer: peer.to_string(), version, req_code, res_code, time: Instant::now(), expire: marker });
        metrics::gauge(&name(TRACKED_GAUGE_NAME, &self.protocol, version, req_code)).inc(1);

        // If we've just inserted the first item, start the expiration timer
        if st.wake.is_none() {
            st.wake = self.spawn_timer(self.timeout);
        }
    }

    fn spawn_timer(self: &Arc<Self>, d: Duration) -> Option<tokio::task::JoinHandle<()>> {
        let handle = tokio::runtime::Handle::try_current().ok()?;
        let t = Arc::downgrade(self);
        Some(handle.spawn(async move {
            tokio::time::sleep(d).await;
            if let Some(t) = t.upgrade() {
                t.clean();
            }
        }))
    }

    /// Go `clean`: called automatically when a preset time passes without a response being
    /// delivered for the first network request.
    fn clean(self: &Arc<Self>) {
        let mut st = self.state.lock().unwrap();

        // Expire anything within a certain threshold (might be no items at all if we raced
        // with the delivery)
        while let Some((&marker, &id)) = st.expire.iter().next() {
            // Stop iterating if the next pending request is still alive
            let req = &st.pending[&id];
            if req.time.elapsed() < self.timeout + Duration::from_millis(5) {
                break;
            }
            // Nope, dead, drop it
            let (version, req_code) = (req.version, req.req_code);
            st.expire.remove(&marker);
            st.pending.remove(&id);

            metrics::gauge(&name(TRACKED_GAUGE_NAME, &self.protocol, version, req_code)).dec(1);
            metrics::meter(&name(LOST_METER_NAME, &self.protocol, version, req_code)).mark(1);
        }
        self.schedule(&mut st);
    }

    /// Go `schedule`: starts a timer to trigger on the expiration of the first network packet.
    fn schedule(self: &Arc<Self>, st: &mut State) {
        let Some((_, id)) = st.expire.iter().next() else {
            st.wake = None;
            return;
        };
        let due = st.pending[id].time + self.timeout;
        st.wake = self.spawn_timer(due.saturating_duration_since(Instant::now()));
    }

    /// Go `Fulfil`: fills a pending request, if any is available, reporting on various
    /// metrics.
    pub fn fulfil(self: &Arc<Self>, peer: &str, version: u32, code: u64, id: u64) {
        if !metrics::enabled() {
            return;
        }
        let mut st = self.state.lock().unwrap();

        // If it's a non existing request, track as stale response
        let Some(req) = st.pending.get(&id) else {
            metrics::meter(&name(STALE_METER_NAME, &self.protocol, version, code)).mark(1);
            return;
        };
        // If the response is funky, it might be some active attack
        if req.peer != peer || req.version != version || req.res_code != code {
            crate::log::warn_v(
                "Network response id collision",
                &[
                    ("have", (format!("{}:{}/{}:{}", peer, self.protocol, version, code)).into()),
                    ("want", (format!("{}:{}/{}:{}", peer, self.protocol, req.version, req.res_code)).into()),
                ],
            );
            return;
        }
        // Everything matches, mark the request serviced and meter it
        let req = st.pending.remove(&id).unwrap();
        let was_head = st.expire.keys().next() == Some(&req.expire);
        st.expire.remove(&req.expire);
        if was_head {
            // Go: `if t.wake.Stop() { t.schedule() }`; a timer that already fired reschedules
            // itself from `clean`.
            if let Some(w) = st.wake.take() {
                if !w.is_finished() {
                    w.abort();
                    self.schedule(&mut st);
                } else {
                    st.wake = Some(w);
                }
            }
        }
        metrics::gauge(&name(TRACKED_GAUGE_NAME, &self.protocol, req.version, req.req_code)).dec(1);
        metrics::histogram(&name(WAIT_HIST_NAME, &self.protocol, req.version, req.req_code)).update(req.time.elapsed().as_micros() as i64);
    }

    /// The number of requests currently tracked.
    pub fn pending(&self) -> usize {
        self.state.lock().unwrap().pending.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{Gauge, Histogram, Meter, MeterFactory};
    use std::sync::OnceLock;

    /// Records every metric operation by name.
    #[derive(Default)]
    struct Recorder {
        values: Mutex<HashMap<String, i64>>,
        hist: Mutex<HashMap<String, Vec<i64>>>,
        notify: tokio::sync::Notify,
    }

    struct Handle(Arc<Recorder>, String);

    impl Meter for Handle {
        fn mark(&self, n: i64) {
            *self.0.values.lock().unwrap().entry(self.1.clone()).or_default() += n;
            self.0.notify.notify_waiters();
        }
    }
    impl Gauge for Handle {
        fn inc(&self, n: i64) {
            *self.0.values.lock().unwrap().entry(self.1.clone()).or_default() += n;
        }
        fn dec(&self, n: i64) {
            *self.0.values.lock().unwrap().entry(self.1.clone()).or_default() -= n;
        }
        fn update(&self, v: i64) {
            self.0.values.lock().unwrap().insert(self.1.clone(), v);
        }
    }
    impl Histogram for Handle {
        fn update(&self, v: i64) {
            self.0.hist.lock().unwrap().entry(self.1.clone()).or_default().push(v);
        }
    }

    struct Factory(Arc<Recorder>);
    impl MeterFactory for Factory {
        fn meter(&self, name: &str) -> Arc<dyn Meter> {
            Arc::new(Handle(self.0.clone(), name.to_string()))
        }
        fn gauge(&self, name: &str) -> Arc<dyn Gauge> {
            Arc::new(Handle(self.0.clone(), name.to_string()))
        }
        fn histogram(&self, name: &str) -> Arc<dyn Histogram> {
            Arc::new(Handle(self.0.clone(), name.to_string()))
        }
    }

    fn recorder() -> Arc<Recorder> {
        static R: OnceLock<Arc<Recorder>> = OnceLock::new();
        R.get_or_init(|| {
            let r = Arc::new(Recorder::default());
            assert!(crate::metrics::set_meter_factory(Arc::new(Factory(r.clone()))), "another test installed a metrics backend");
            r
        })
        .clone()
    }

    fn val(r: &Recorder, n: &str) -> i64 {
        r.values.lock().unwrap().get(n).copied().unwrap_or(0)
    }

    #[test]
    fn metric_names_match_go_format() {
        // Go: fmt.Sprintf("%s/%s/%d/%#02x", ...)
        assert_eq!(name("p2p/tracked", "eth", 66, 0x1), "p2p/tracked/eth/66/0x1");
        assert_eq!(name("p2p/lost", "snap", 1, 0x0), "p2p/lost/snap/1/0x0");
        assert_eq!(name("p2p/wait", "eth", 68, 0x1f), "p2p/wait/eth/68/0x1f");
    }

    #[tokio::test]
    async fn track_fulfil_stale_and_mismatch() {
        let r = recorder();
        let t = Tracker::new("tt1", Duration::from_secs(60));
        t.track("peerA", 66, 0x03, 0x04, 1);
        assert_eq!(val(&r, "p2p/tracked/tt1/66/0x3"), 1);
        assert_eq!(t.pending(), 1);
        // duplicate id: ignored
        t.track("peerA", 66, 0x03, 0x04, 1);
        assert_eq!(val(&r, "p2p/tracked/tt1/66/0x3"), 1);
        // wrong peer / version / code: warns, request stays pending
        t.fulfil("peerB", 66, 0x04, 1);
        t.fulfil("peerA", 67, 0x04, 1);
        t.fulfil("peerA", 66, 0x05, 1);
        assert_eq!(t.pending(), 1);
        // unknown id: stale
        t.fulfil("peerA", 66, 0x04, 99);
        assert_eq!(val(&r, "p2p/stale/tt1/66/0x4"), 1);
        // matching response
        t.fulfil("peerA", 66, 0x04, 1);
        assert_eq!(t.pending(), 0);
        assert_eq!(val(&r, "p2p/tracked/tt1/66/0x3"), 0);
        assert_eq!(r.hist.lock().unwrap()["p2p/wait/tt1/66/0x3"].len(), 1);
    }

    #[tokio::test]
    async fn unanswered_requests_expire_as_lost() {
        let r = recorder();
        let t = Tracker::new("tt2", Duration::from_millis(30));
        t.track("p", 1, 0x10, 0x11, 7);
        t.track("p", 1, 0x10, 0x11, 8);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let n = r.notify.notified();
                if val(&r, "p2p/lost/tt2/1/0x10") == 2 {
                    break;
                }
                n.await;
            }
        })
        .await
        .expect("requests were not expired");
        assert_eq!(t.pending(), 0);
        assert_eq!(val(&r, "p2p/tracked/tt2/1/0x10"), 0);
        // a late response is stale
        t.fulfil("p", 1, 0x11, 7);
        assert_eq!(val(&r, "p2p/stale/tt2/1/0x11"), 1);
    }

    #[tokio::test]
    async fn fulfilling_the_head_reschedules_the_timer() {
        let r = recorder();
        let t = Tracker::new("tt3", Duration::from_millis(40));
        t.track("p", 1, 0x20, 0x21, 1);
        tokio::time::sleep(Duration::from_millis(15)).await;
        t.track("p", 1, 0x20, 0x21, 2);
        // answer the head: the timer must move to the second request, which then expires
        t.fulfil("p", 1, 0x21, 1);
        assert_eq!(t.pending(), 1);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let n = r.notify.notified();
                if val(&r, "p2p/lost/tt3/1/0x20") == 1 {
                    break;
                }
                n.await;
            }
        })
        .await
        .expect("second request was not expired");
        assert_eq!(t.pending(), 0);
    }
}
