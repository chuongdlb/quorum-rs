//! Port of `common/mclock`: a monotonic clock source, the [`Clock`] abstraction, the
//! [`System`] clock and the [`Simulated`] clock for reproducible time-sensitive tests.
//!
//! Go channels map to `std::sync::mpsc` (`sync_channel(1)`); `select` with a `default`
//! case maps to `try_recv`.

use crate::duration::Duration;
use crate::heap;
use std::collections::BinaryHeap;
use std::cmp::Reverse;
use std::fmt;
use std::sync::atomic::{AtomicI64, AtomicIsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration as StdDuration;

/// Go `mclock.AbsTime`: absolute monotonic time in nanoseconds.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Debug)]
pub struct AbsTime(pub i64);

impl fmt::Display for AbsTime {
    /// Go prints `AbsTime` with `%v` as the raw int64.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl AbsTime {
    /// Go `AbsTime.Add`: t + d.
    #[allow(clippy::should_implement_trait)]
    pub fn add(self, d: Duration) -> AbsTime {
        AbsTime(self.0.wrapping_add(d.0))
    }

    /// Go `AbsTime.Sub`: t - t2 as a duration.
    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, t2: AbsTime) -> Duration {
        Duration(self.0.wrapping_sub(t2.0))
    }
}

/// Go `mclock.Now`: the current absolute monotonic time (`CLOCK_MONOTONIC`, like
/// `runtime.nanotime`).
pub fn now() -> AbsTime {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: ts is a valid out pointer; CLOCK_MONOTONIC is supported on all targets we build.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    AbsTime(ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64)
}

/// Go `mclock.Timer`: a cancellable event created by `AfterFunc`.
pub trait Timer: Send {
    /// Cancels the timer. It returns false if the timer has already expired or been stopped.
    fn stop(&self) -> bool;
}

/// Go `mclock.ChanTimer`: a cancellable event created by `NewTimer`.
pub trait ChanTimer: Timer {
    /// The channel returned by `c` receives a value when the timer expires.
    fn c(&self) -> &Receiver<AbsTime>;
    /// Reschedules the timer with a new timeout. It should be invoked only on stopped or
    /// expired timers with drained channels.
    fn reset(&self, d: Duration);
}

/// Go `mclock.Clock`: makes it possible to replace the monotonic system clock with a
/// simulated clock.
pub trait Clock: Send + Sync {
    fn now(&self) -> AbsTime;
    fn sleep(&self, d: Duration);
    fn new_timer(&self, d: Duration) -> Box<dyn ChanTimer>;
    /// Returns a channel which receives the current time after `d` has elapsed.
    fn after(&self, d: Duration) -> Receiver<AbsTime>;
    /// Runs `f` after the duration has elapsed (on a new thread for the system clock; on the
    /// goroutine/thread calling `run` for the simulated clock).
    fn after_func(&self, d: Duration, f: Box<dyn FnOnce() + Send>) -> Box<dyn Timer>;
}

// ---------------------------------------------------------------------------------------
// System clock
// ---------------------------------------------------------------------------------------

/// Go `mclock.System`: implements [`Clock`] using the system clock.
#[derive(Clone, Copy, Default, Debug)]
pub struct System;

enum Action {
    /// non-blocking send of the current time (Go `select { case ch <- c.Now(): default: }`)
    Send(SyncSender<AbsTime>),
    Func(Option<Box<dyn FnOnce() + Send>>),
}

struct SysState {
    /// bumped by Stop/Reset to invalidate queued heap entries
    gen: u64,
    active: bool,
    action: Action,
}

struct SysTimer {
    state: Mutex<SysState>,
}

struct Entry {
    at: AbsTime,
    seq: u64,
    gen: u64,
    timer: Arc<SysTimer>,
}

impl PartialEq for Entry {
    fn eq(&self, o: &Self) -> bool {
        (self.at, self.seq) == (o.at, o.seq)
    }
}
impl Eq for Entry {}
impl PartialOrd for Entry {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Entry {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        (self.at, self.seq).cmp(&(o.at, o.seq))
    }
}

struct Wheel {
    heap: BinaryHeap<Reverse<Entry>>,
    seq: u64,
    stale: usize,
}

struct Service {
    wheel: Mutex<Wheel>,
    cv: Condvar,
}

/// One lazily started thread multiplexes all system timers, like the Go runtime's timer
/// heap (so footprint does not grow with a thread per timer).
fn service() -> &'static Arc<Service> {
    static SERVICE: OnceLock<Arc<Service>> = OnceLock::new();
    SERVICE.get_or_init(|| {
        let svc = Arc::new(Service {
            wheel: Mutex::new(Wheel { heap: BinaryHeap::new(), seq: 0, stale: 0 }),
            cv: Condvar::new(),
        });
        let s2 = svc.clone();
        std::thread::Builder::new()
            .name("mclock-timers".into())
            .spawn(move || timer_loop(s2))
            .expect("spawn timer thread");
        svc
    })
}

fn timer_loop(svc: Arc<Service>) {
    let mut wheel = svc.wheel.lock().unwrap();
    loop {
        let t = now();
        let mut due: Vec<Entry> = Vec::new();
        while let Some(Reverse(top)) = wheel.heap.peek() {
            if top.at <= t {
                let Reverse(e) = wheel.heap.pop().unwrap();
                due.push(e);
            } else {
                break;
            }
        }
        if !due.is_empty() {
            drop(wheel);
            for e in due {
                fire(&e);
            }
            wheel = svc.wheel.lock().unwrap();
            continue;
        }
        wheel = match wheel.heap.peek() {
            None => svc.cv.wait(wheel).unwrap(),
            Some(Reverse(top)) => {
                let wait = StdDuration::from_nanos((top.at.0 - t.0).max(0) as u64);
                svc.cv.wait_timeout(wheel, wait).unwrap().0
            }
        };
    }
}

fn fire(e: &Entry) {
    let mut st = e.timer.state.lock().unwrap();
    if st.gen != e.gen || !st.active {
        return; // stopped or rescheduled since
    }
    st.active = false;
    match &mut st.action {
        Action::Send(tx) => match tx.try_send(now()) {
            Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
        },
        Action::Func(f) => {
            if let Some(f) = f.take() {
                drop(st);
                // Go runs the AfterFunc callback on its own goroutine
                std::thread::spawn(f);
            }
        }
    }
}

impl SysTimer {
    fn schedule(self: &Arc<Self>, d: Duration, reuse_gen: bool) {
        let svc = service();
        let mut st = self.state.lock().unwrap();
        let was_active = st.active;
        if !reuse_gen {
            st.gen += 1;
        }
        st.active = true;
        let gen = st.gen;
        drop(st);
        let mut w = svc.wheel.lock().unwrap();
        if was_active {
            w.stale += 1;
        }
        w.seq += 1;
        let seq = w.seq;
        let at = now().add(d);
        let earlier = w.heap.peek().map_or(true, |Reverse(top)| at < top.at);
        w.heap.push(Reverse(Entry { at, seq, gen, timer: self.clone() }));
        if w.stale > 64 && w.stale > w.heap.len() / 2 {
            // purge stopped/rescheduled entries so Stop/Reset churn does not accumulate
            let old = std::mem::take(&mut w.heap);
            w.heap = old
                .into_iter()
                .filter(|Reverse(e)| {
                    let st = e.timer.state.lock().unwrap();
                    st.gen == e.gen && st.active
                })
                .collect();
            w.stale = 0;
        }
        drop(w);
        if earlier {
            svc.cv.notify_one();
        }
    }

    fn stop(&self) -> bool {
        let mut st = self.state.lock().unwrap();
        if !st.active {
            return false;
        }
        st.active = false;
        st.gen += 1;
        drop(st);
        service().wheel.lock().unwrap().stale += 1;
        true
    }
}

struct SystemTimer {
    t: Arc<SysTimer>,
    ch: Receiver<AbsTime>,
}

struct SystemFuncTimer {
    t: Arc<SysTimer>,
}

impl Timer for SystemTimer {
    fn stop(&self) -> bool {
        self.t.stop()
    }
}
impl ChanTimer for SystemTimer {
    fn c(&self) -> &Receiver<AbsTime> {
        &self.ch
    }
    fn reset(&self, d: Duration) {
        self.t.schedule(d, false)
    }
}
impl Timer for SystemFuncTimer {
    fn stop(&self) -> bool {
        self.t.stop()
    }
}

impl Clock for System {
    fn now(&self) -> AbsTime {
        now()
    }

    fn sleep(&self, d: Duration) {
        if let Some(d) = d.to_std() {
            std::thread::sleep(d);
        }
    }

    fn new_timer(&self, d: Duration) -> Box<dyn ChanTimer> {
        let (tx, rx) = sync_channel(1);
        let t = Arc::new(SysTimer { state: Mutex::new(SysState { gen: 0, active: false, action: Action::Send(tx) }) });
        t.schedule(d, false);
        Box::new(SystemTimer { t, ch: rx })
    }

    fn after(&self, d: Duration) -> Receiver<AbsTime> {
        let (tx, rx) = sync_channel(1);
        let t = Arc::new(SysTimer { state: Mutex::new(SysState { gen: 0, active: false, action: Action::Send(tx) }) });
        t.schedule(d, false);
        rx
    }

    fn after_func(&self, d: Duration, f: Box<dyn FnOnce() + Send>) -> Box<dyn Timer> {
        let t = Arc::new(SysTimer { state: Mutex::new(SysState { gen: 0, active: false, action: Action::Func(Some(f)) }) });
        t.schedule(d, false);
        Box::new(SystemFuncTimer { t })
    }
}

// ---------------------------------------------------------------------------------------
// Simulated clock
// ---------------------------------------------------------------------------------------

type DoFn = Arc<dyn Fn(AbsTime) + Send + Sync>;

/// Go `simTimer`; `at`/`index` are only accessed while holding the clock's mutex.
struct SimNode {
    at: AtomicI64,
    index: AtomicIsize, // position in scheduled, -1 when not scheduled
    do_fn: DoFn,
    has_chan: bool,
}

struct SimState {
    now: AbsTime,
    scheduled: Vec<Arc<SimNode>>,
}

struct SimInner {
    mu: Mutex<SimState>,
    cond: Condvar,
}

/// Go `simTimerHeap` as a `heap::Interface`.
struct SimTimerHeap<'a>(&'a mut Vec<Arc<SimNode>>);

impl heap::Interface for SimTimerHeap<'_> {
    type Item = Arc<SimNode>;
    fn len(&self) -> usize {
        self.0.len()
    }
    fn less(&self, i: usize, j: usize) -> bool {
        self.0[i].at.load(Ordering::Relaxed) < self.0[j].at.load(Ordering::Relaxed)
    }
    fn swap(&mut self, i: usize, j: usize) {
        self.0.swap(i, j);
        self.0[i].index.store(i as isize, Ordering::Relaxed);
        self.0[j].index.store(j as isize, Ordering::Relaxed);
    }
    fn push(&mut self, t: Arc<SimNode>) {
        t.index.store(self.0.len() as isize, Ordering::Relaxed);
        self.0.push(t);
    }
    fn pop(&mut self) -> Arc<SimNode> {
        let t = self.0.pop().expect("pop of empty simTimerHeap");
        t.index.store(-1, Ordering::Relaxed);
        t
    }
}

/// Go `mclock.Simulated`: a virtual [`Clock`] for reproducible time-sensitive tests. It
/// simulates a scheduler on a virtual timescale where actual processing takes zero time.
///
/// The virtual clock doesn't advance on its own, call [`Simulated::run`] to advance it and
/// execute timers. Cloning shares the same clock (a Go `*Simulated`).
#[derive(Clone)]
pub struct Simulated {
    inner: Arc<SimInner>,
}

impl Default for Simulated {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Simulated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Simulated").field("now", &self.now()).field("active_timers", &self.active_timers()).finish()
    }
}

struct SimChanTimer {
    node: Arc<SimNode>,
    s: Arc<SimInner>,
    ch: Option<Receiver<AbsTime>>,
}

impl Simulated {
    pub fn new() -> Self {
        Simulated {
            inner: Arc::new(SimInner { mu: Mutex::new(SimState { now: AbsTime(0), scheduled: Vec::new() }), cond: Condvar::new() }),
        }
    }

    /// Moves the clock by the given duration, executing all timers before that duration.
    pub fn run(&self, d: Duration) {
        let mut st = self.inner.mu.lock().unwrap();
        let end = AbsTime(st.now.0.wrapping_add(d.0));
        let mut todo: Vec<(DoFn, AbsTime)> = Vec::new();
        while !st.scheduled.is_empty() && AbsTime(st.scheduled[0].at.load(Ordering::Relaxed)) <= end {
            let ev = heap::pop(&mut SimTimerHeap(&mut st.scheduled));
            todo.push((ev.do_fn.clone(), AbsTime(ev.at.load(Ordering::Relaxed))));
        }
        st.now = end;
        drop(st);
        for (f, at) in todo {
            f(at);
        }
    }

    /// Returns the number of timers that haven't fired.
    pub fn active_timers(&self) -> usize {
        self.inner.mu.lock().unwrap().scheduled.len()
    }

    /// Waits until the clock has at least `n` scheduled timers.
    pub fn wait_for_timers(&self, n: usize) {
        let mut st = self.inner.mu.lock().unwrap();
        while st.scheduled.len() < n {
            st = self.inner.cond.wait(st).unwrap();
        }
    }

    fn schedule(&self, st: &mut SimState, d: Duration, has_chan: bool, do_fn: DoFn) -> Arc<SimNode> {
        let at = st.now.0.wrapping_add(d.0);
        let ev = Arc::new(SimNode { at: AtomicI64::new(at), index: AtomicIsize::new(-1), do_fn, has_chan });
        heap::push(&mut SimTimerHeap(&mut st.scheduled), ev.clone());
        self.inner.cond.notify_all();
        ev
    }

    fn new_timer_inner(&self, d: Duration) -> SimChanTimer {
        let mut st = self.inner.mu.lock().unwrap();
        let (tx, rx) = sync_channel::<AbsTime>(1);
        // Go: `ch <- timer.at` (blocking send on a channel of capacity 1)
        let do_fn: DoFn = Arc::new(move |at| {
            let _ = tx.send(at);
        });
        let node = self.schedule(&mut st, d, true, do_fn);
        SimChanTimer { node, s: self.inner.clone(), ch: Some(rx) }
    }
}

impl Timer for SimChanTimer {
    fn stop(&self) -> bool {
        let mut st = self.s.mu.lock().unwrap();
        let idx = self.node.index.load(Ordering::Relaxed);
        if idx < 0 {
            return false;
        }
        heap::remove(&mut SimTimerHeap(&mut st.scheduled), idx as usize);
        self.s.cond.notify_all();
        self.node.index.store(-1, Ordering::Relaxed);
        true
    }
}

impl ChanTimer for SimChanTimer {
    fn c(&self) -> &Receiver<AbsTime> {
        assert!(self.node.has_chan, "mclock: C() on timer created by AfterFunc");
        self.ch.as_ref().expect("mclock: C() on timer created by AfterFunc")
    }

    fn reset(&self, d: Duration) {
        assert!(self.node.has_chan, "mclock: Reset() on timer created by AfterFunc");
        let mut st = self.s.mu.lock().unwrap();
        self.node.at.store(st.now.0.wrapping_add(d.0), Ordering::Relaxed);
        let idx = self.node.index.load(Ordering::Relaxed);
        if idx < 0 {
            heap::push(&mut SimTimerHeap(&mut st.scheduled), self.node.clone()); // already expired
        } else {
            heap::fix(&mut SimTimerHeap(&mut st.scheduled), idx as usize); // hasn't fired yet, reschedule
        }
        self.s.cond.notify_all();
    }
}

/// Timer returned by `after_func`; `c`/`reset` panic like Go.
struct SimFuncTimer(SimChanTimer);

impl Timer for SimFuncTimer {
    fn stop(&self) -> bool {
        self.0.stop()
    }
}

impl Clock for Simulated {
    fn now(&self) -> AbsTime {
        self.inner.mu.lock().unwrap().now
    }

    /// Blocks until the clock has advanced by `d`.
    fn sleep(&self, d: Duration) {
        let rx = self.after(d);
        let _ = rx.recv();
    }

    fn new_timer(&self, d: Duration) -> Box<dyn ChanTimer> {
        Box::new(self.new_timer_inner(d))
    }

    fn after(&self, d: Duration) -> Receiver<AbsTime> {
        let mut t = self.new_timer_inner(d);
        t.ch.take().expect("channel")
    }

    /// Runs `f` after the clock has advanced by `d`. Unlike with the system clock, `f` runs
    /// on the thread that calls `run`.
    fn after_func(&self, d: Duration, f: Box<dyn FnOnce() + Send>) -> Box<dyn Timer> {
        let mut st = self.inner.mu.lock().unwrap();
        let cell = Mutex::new(Some(f));
        let do_fn: DoFn = Arc::new(move |_| {
            if let Some(f) = cell.lock().unwrap().take() {
                f()
            }
        });
        let node = self.schedule(&mut st, d, false, do_fn);
        Box::new(SimFuncTimer(SimChanTimer { node, s: self.inner.clone(), ch: None }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::TryRecvError;

    fn _assert_clock<T: Clock>() {}
    #[allow(dead_code)]
    fn clocks_implement_trait() {
        _assert_clock::<System>();
        _assert_clock::<Simulated>();
    }

    const MINUTE: Duration = Duration::MINUTE;
    const HOUR: Duration = Duration::HOUR;

    #[test]
    fn simulated_after() {
        let (timeout, offset, adv) = (30 * MINUTE, 99 * HOUR, 11 * MINUTE);
        let c = Simulated::new();
        c.run(offset);

        let end = c.now().add(timeout);
        let ch = c.after(timeout);
        while c.now() < end.add(-adv) {
            c.run(adv);
            assert_eq!(ch.try_recv(), Err(TryRecvError::Empty), "Timer fired early");
        }

        c.run(adv);
        match ch.try_recv() {
            Ok(stamp) => {
                let want = AbsTime(0).add(offset).add(timeout);
                assert_eq!(stamp, want, "Wrong time sent on timer channel");
            }
            Err(_) => panic!("Timer didn't fire"),
        }
    }

    #[test]
    fn simulated_after_func() {
        let c = Simulated::new();

        let called1 = Arc::new(AtomicBool::new(false));
        let c1 = called1.clone();
        let timer1 = c.after_func(Duration::MILLISECOND * 100, Box::new(move || c1.store(true, Ordering::SeqCst)));
        assert_eq!(c.active_timers(), 1, "active timers, want one");
        assert!(timer1.stop(), "Stop returned false even though timer didn't fire");
        assert_eq!(c.active_timers(), 0);
        assert!(!called1.load(Ordering::SeqCst), "timer 1 called");
        assert!(!timer1.stop(), "Stop returned true after timer was already stopped");

        let called2 = Arc::new(AtomicBool::new(false));
        let c2 = called2.clone();
        let timer2 = c.after_func(Duration::MILLISECOND * 100, Box::new(move || c2.store(true, Ordering::SeqCst)));
        c.run(Duration::MILLISECOND * 50);
        assert!(!called2.load(Ordering::SeqCst), "timer 2 called");
        c.run(Duration::MILLISECOND * 51);
        assert!(called2.load(Ordering::SeqCst), "timer 2 not called");
        assert!(!timer2.stop(), "Stop returned true after timer has fired");
    }

    #[test]
    fn simulated_sleep() {
        let c = Simulated::new();
        let timeout = HOUR;
        let (tx, rx) = std::sync::mpsc::channel();
        let c2 = c.clone();
        std::thread::spawn(move || {
            c2.sleep(timeout);
            tx.send(c2.now()).unwrap();
        });

        c.wait_for_timers(1);
        c.run(timeout * 2);
        match rx.recv_timeout(StdDuration::from_secs(5)) {
            Ok(stamp) => assert_eq!(stamp, AbsTime((timeout * 2).0), "Wrong time after sleep"),
            Err(_) => panic!("Sleep didn't return in time"),
        }
    }

    #[test]
    fn simulated_timer_reset() {
        let c = Simulated::new();
        let timeout = HOUR;
        let timer = c.new_timer(timeout);
        c.run(timeout * 2);
        match timer.c().try_recv() {
            Ok(ftime) => assert_eq!(ftime, AbsTime(timeout.0), "wrong time sent on timer channel"),
            Err(_) => panic!("timer didn't fire"),
        }

        timer.reset(timeout);
        c.run(timeout * 2);
        match timer.c().try_recv() {
            Ok(ftime) => assert_eq!(ftime, AbsTime((timeout * 3).0), "wrong time sent on timer channel"),
            Err(_) => panic!("timer didn't fire again"),
        }
    }

    #[test]
    fn simulated_timer_stop() {
        let c = Simulated::new();
        let timeout = HOUR;
        let timer = c.new_timer(timeout);
        c.run(timeout * 2);
        assert!(!timer.stop(), "Stop returned true for fired timer");
        assert!(timer.c().try_recv().is_ok(), "timer didn't fire");
    }

    // ---- differential: random timer scripts replayed against vectors from Go ----

    #[test]
    fn go_differential_simulated_scripts() {
        use serde_json::Value;
        let all: Value = serde_json::from_str(include_str!("../tests/data/mclock.json")).unwrap();
        let scripts = all["scripts"].as_array().unwrap();
        assert!(scripts.len() >= 50);
        let mut equal_at_pops = 0;
        for (n, sc) in scripts.iter().enumerate() {
            let ops = sc["ops"].as_array().unwrap();
            let results = sc["results"].as_array().unwrap();
            assert_eq!(ops.len(), results.len());
            let c = Simulated::new();
            enum H {
                Func(Box<dyn Timer>),
                Chan(Box<dyn ChanTimer>),
            }
            let mut handles: Vec<H> = vec![];
            let fired: Arc<Mutex<Vec<i64>>> = Arc::new(Mutex::new(vec![]));
            for (i, (op, want)) in ops.iter().zip(results).enumerate() {
                let d = Duration(op["d"].as_i64().unwrap_or(0));
                let id = op["id"].as_i64().unwrap_or(-1);
                match op["op"].as_str().unwrap() {
                    "after_func" => {
                        let f = fired.clone();
                        handles.push(H::Func(c.after_func(d, Box::new(move || f.lock().unwrap().push(id)))));
                    }
                    "new_timer" => handles.push(H::Chan(c.new_timer(d))),
                    "stop" => {
                        let got = match &handles[id as usize] {
                            H::Func(t) => t.stop(),
                            H::Chan(t) => t.stop(),
                        };
                        assert_eq!(Value::Bool(got), *want, "script {n} op {i} stop");
                    }
                    "reset" => match &handles[id as usize] {
                        H::Chan(t) => t.reset(d),
                        H::Func(_) => unreachable!(),
                    },
                    "run" => {
                        fired.lock().unwrap().clear();
                        c.run(d);
                        let mut chans = vec![];
                        for (hid, h) in handles.iter().enumerate() {
                            if let H::Chan(t) = h {
                                if let Ok(v) = t.c().try_recv() {
                                    chans.push(serde_json::json!([hid, v.0]));
                                }
                            }
                        }
                        let got = serde_json::json!({
                            "fired": fired.lock().unwrap().clone(),
                            "chan": chans,
                            "now": c.now().0,
                            "active": c.active_timers(),
                        });
                        if want["fired"].as_array().unwrap().len() > 1 {
                            equal_at_pops += 1;
                        }
                        assert_eq!(got, *want, "script {n} op {i} run");
                    }
                    "active" => assert_eq!(serde_json::json!(c.active_timers()), *want, "script {n} op {i}"),
                    o => panic!("unknown op {o}"),
                }
            }
        }
        assert!(equal_at_pops > 20, "scripts must exercise multi-timer runs, got {equal_at_pops}");
    }

    // ---- system clock ----

    #[test]
    fn system_now_is_monotonic_and_arithmetic() {
        let a = now();
        let b = now();
        assert!(b >= a);
        assert_eq!(a.add(Duration::SECOND).sub(a), Duration::SECOND);
        assert!(a.0 > 0);
    }

    #[test]
    fn system_timers() {
        let c = System;
        let start = c.now();
        let rx = c.after(Duration::MILLISECOND * 30);
        let t = rx.recv_timeout(StdDuration::from_secs(5)).expect("After fired");
        assert!(t.sub(start) >= Duration::MILLISECOND * 29, "fired too early: {}", t.sub(start));

        // NewTimer: stop before expiry returns true, nothing delivered
        let timer = c.new_timer(Duration::SECOND * 60);
        assert!(timer.stop());
        assert!(!timer.stop());
        assert!(timer.c().try_recv().is_err());
        // Reset on stopped timer re-arms it
        timer.reset(Duration::MILLISECOND * 10);
        assert!(timer.c().recv_timeout(StdDuration::from_secs(5)).is_ok());
        assert!(!timer.stop(), "expired timer: Stop is false");

        // AfterFunc runs once; Stop after run reports false
        let (tx, rx) = std::sync::mpsc::channel();
        let ft = c.after_func(Duration::MILLISECOND * 10, Box::new(move || tx.send(1).unwrap()));
        assert_eq!(rx.recv_timeout(StdDuration::from_secs(5)).unwrap(), 1);
        assert!(!ft.stop());
        // Stopped AfterFunc never runs
        let (tx, rx) = std::sync::mpsc::channel::<i32>();
        let ft = c.after_func(Duration::MILLISECOND * 20, Box::new(move || tx.send(2).unwrap()));
        assert!(ft.stop());
        assert!(rx.recv_timeout(StdDuration::from_millis(100)).is_err());

        // Sleep
        let s = now();
        c.sleep(Duration::MILLISECOND * 20);
        assert!(now().sub(s) >= Duration::MILLISECOND * 19);
        c.sleep(Duration(-5)); // negative sleeps return immediately

        // many timers fire in deadline order
        let (tx, rx) = std::sync::mpsc::channel();
        let mut keep = vec![];
        // Deadline gaps are kept wide (100-200 ms) so coarse timer wake-ups / scheduler jitter
        // cannot reorder two adjacent timers on a loaded machine.
        for (i, ms) in [600i64, 100, 400, 200, 500].iter().enumerate() {
            let tx = tx.clone();
            keep.push(c.after_func(Duration::MILLISECOND * *ms, Box::new(move || tx.send(i).unwrap())));
        }
        let got: Vec<usize> = (0..5).map(|_| rx.recv_timeout(StdDuration::from_secs(5)).unwrap()).collect();
        assert_eq!(got, vec![1, 3, 2, 4, 0]);
    }
}
