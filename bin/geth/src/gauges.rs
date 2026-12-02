//! The gauges Go's core updates at the places where it changes them, read here from the outside
//! (the owning crates carry no instrumentation): `chain/head/block` (`core/blockchain.go`
//! `headBlockGauge`, updated in `writeHeadBlock`) and `txpool/pending`, `txpool/queued`,
//! `txpool/local` (`core/tx_pool.go`, updated when the pool is reset or promoted). A poller thread
//! reads the head every 200 ms and the pool every second, so a value can trail Go's by that much;
//! that is below the resolution of a Prometheus scrape. Registered only when metrics collection is on (`--metrics`),
//! as Go's constructors return no-op gauges otherwise.

use crate::ethereum::Ethereum;
use quorum_metrics::new_registered_gauge;
use std::sync::Arc;
use std::time::Duration;

const POLL: Duration = Duration::from_millis(200);
/// the pool is read every `POOL_EVERY` polls (it takes the pool lock and copies the content)
const POOL_EVERY: u32 = 5;

/// Starts the poller; the thread ends with the process.
pub fn start(eth: &Arc<Ethereum>) {
    if !quorum_metrics::enabled() {
        return;
    }
    let head = new_registered_gauge("chain/head/block", None);
    let pending = new_registered_gauge("txpool/pending", None);
    let queued = new_registered_gauge("txpool/queued", None);
    let local = new_registered_gauge("txpool/local", None);
    let eth = Arc::downgrade(eth);
    let _ = std::thread::Builder::new().name("gauges".into()).spawn(move || {
        let mut n = 0u32;
        loop {
            n = n.wrapping_add(1);
            let Some(eth) = eth.upgrade() else { return };
            head.update(eth.blockchain.current_block().number_u64() as i64);
            if n % POOL_EVERY == 0 {
                pool_gauges(&eth, &pending, &queued, &local);
            }
            drop(eth);
            std::thread::sleep(POLL);
        }
    });
}

fn pool_gauges(eth: &Arc<Ethereum>, pending: &Arc<dyn quorum_metrics::Gauge>, queued: &Arc<dyn quorum_metrics::Gauge>, local: &Arc<dyn quorum_metrics::Gauge>) {
    {
        let (p, q) = eth.tx_pool.stats();
        pending.update(p as i64);
        queued.update(q as i64);
        // Go's `localGauge` counts the transactions of local accounts in the pool (Inc when one is
        // added, Dec when one leaves), not the accounts
        let locals: std::collections::HashSet<_> = eth.tx_pool.locals().into_iter().collect();
        let n = if locals.is_empty() {
            0
        } else {
            let (pend, queue) = eth.tx_pool.content();
            pend.iter().chain(queue.iter()).filter(|(a, _)| locals.contains(*a)).map(|(_, l)| l.len()).sum::<usize>()
        };
        local.update(n as i64);
    }
}
