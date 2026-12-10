//! Port of `metrics/runtime.go`, `debug.go`, `cpu*.go`, `disk*.go` and
//! `CollectProcessMetrics`.
//!
//! Go reports statistics of its own runtime (`runtime.MemStats`, GC pauses, goroutines).
//! A Rust process has no garbage collector and no goroutines, so the mapping is:
//!
//! | Go                               | Rust source                                   |
//! |----------------------------------|-----------------------------------------------|
//! | `MemStats.Alloc/HeapAlloc/HeapInuse` | resident set size of the process          |
//! | `MemStats.Sys/HeapSys/TotalAlloc`    | resident set size (peak for `Sys`)        |
//! | `NumThread`, `system/cpu/threads`    | live OS threads of the process            |
//! | `NumGoroutine`, `system/cpu/goroutines` | live OS threads (closest unit)         |
//! | `ReadMemStats` timer                 | time taken to read the figures above      |
//! | `system/cpu/*`                       | `/proc/stat` and `getrusage` (global figures only on Linux) |
//! | `system/disk/*`                      | `/proc/<pid>/io` (Linux only; error elsewhere, as Go's `disk_nop.go`) |
//! | everything GC related (`NumGC`, `PauseNs`, `PauseTotalNs`, `LastGC`, `NextGC`, `GCCPUFraction`, `Mallocs`, `Frees`, `Lookups`, `*Sys`, `MSpan*`, `MCache*`, `DebugGC`, `EnableGC`, `NumCgoCall`, `debug.GCStats.*`) | no equivalent: reported as 0 |

use crate::counter::{get_or_register_counter, Counter};
use crate::gauge::{get_or_register_gauge, new_gauge, new_gauge_float64, Gauge, GaugeFloat64};
use crate::histogram::{new_histogram, Histogram};
use crate::meter::{get_or_register_meter, Meter};
use crate::registry::{default_registry, Metric, Registry};
use crate::sample::ExpDecaySample;
use crate::timer::{new_timer, Timer};
use crate::enabled;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Go `CPUStats`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuStats {
    /// Time spent by the CPU working on all processes (clock ticks, 100 per second).
    pub global_time: i64,
    /// Time spent waiting on disk for all processes.
    pub global_wait: i64,
    /// Time spent by the CPU working on this process.
    pub local_time: i64,
}

/// Go `DiskStats`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskStats {
    pub read_count: i64,
    pub read_bytes: i64,
    pub write_count: i64,
    pub write_bytes: i64,
}

/// Go `getProcessCPUTime`: user plus system time of this process in 1/100 s.
pub fn get_process_cpu_time() -> i64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } != 0 {
        quorum_log::warn!("Failed to retrieve CPU time", "err" => std::io::Error::last_os_error().to_string());
        return 0;
    }
    (usage.ru_utime.tv_sec as i64 + usage.ru_stime.tv_sec as i64) * 100 + (usage.ru_utime.tv_usec as i64 + usage.ru_stime.tv_usec as i64) / 10000
}

/// Go `ReadCPUStats`.
pub fn read_cpu_stats(stats: &mut CpuStats) {
    #[cfg(target_os = "linux")]
    {
        match std::fs::read_to_string("/proc/stat") {
            Ok(text) => {
                if let Some(line) = text.lines().next() {
                    let f: Vec<i64> = line.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
                    if f.len() >= 5 {
                        // user nice system idle iowait
                        stats.global_time = f[0] + f[1] + f[2];
                        stats.global_wait = f[4];
                    }
                } else {
                    quorum_log::error!("Empty cpu stats");
                    return;
                }
            }
            Err(e) => {
                quorum_log::error!("Could not read cpu stats", "err" => e.to_string());
                return;
            }
        }
    }
    stats.local_time = get_process_cpu_time();
}

/// Go `ReadDiskStats`.
pub fn read_disk_stats(stats: &mut DiskStats) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string(format!("/proc/{}/io", std::process::id())).map_err(|e| e.to_string())?;
        for line in text.lines() {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() != 2 {
                continue;
            }
            let key = parts[0].trim();
            let value: i64 = parts[1].trim().parse().map_err(|e: std::num::ParseIntError| e.to_string())?;
            match key {
                "syscr" => stats.read_count = value,
                "syscw" => stats.write_count = value,
                "rchar" => stats.read_bytes = value,
                "wchar" => stats.write_bytes = value,
                _ => {}
            }
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = stats;
        Err("Not implemented".to_string())
    }
}

/// Resident memory of the process in bytes (0 when unavailable).
pub fn process_rss_bytes() -> i64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(s) = std::fs::read_to_string("/proc/self/statm") {
            if let Some(pages) = s.split_whitespace().nth(1).and_then(|x| x.parse::<i64>().ok()) {
                return pages * 4096;
            }
        }
        0
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Peak resident size (bytes on macOS).
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } == 0 {
            usage.ru_maxrss as i64
        } else {
            0
        }
    }
}

/// Number of live OS threads of this process (Go's `threadcreate` profile count).
pub fn thread_count() -> i64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(s) = std::fs::read_to_string("/proc/self/status") {
            for l in s.lines() {
                if let Some(v) = l.strip_prefix("Threads:") {
                    return v.trim().parse().unwrap_or(0);
                }
            }
        }
        0
    }
    #[cfg(target_os = "macos")]
    {
        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        let n = unsafe { libc::proc_pidinfo(std::process::id() as libc::c_int, libc::PROC_PIDTASKINFO, 0, &mut info as *mut _ as *mut libc::c_void, size) };
        if n == size {
            info.pti_threadnum as i64
        } else {
            0
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        0
    }
}

/// The state Go's `CollectProcessMetrics` loop keeps between iterations.
pub struct ProcessCollector {
    refresh_freq: i64,
    cpu: [CpuStats; 2],
    disk: [DiskStats; 2],
    cpu_sys_load: Arc<dyn Gauge>,
    cpu_sys_wait: Arc<dyn Gauge>,
    cpu_proc_load: Arc<dyn Gauge>,
    cpu_threads: Arc<dyn Gauge>,
    cpu_goroutines: Arc<dyn Gauge>,
    mem_held: Arc<dyn Gauge>,
    mem_used: Arc<dyn Gauge>,
    disk_reads: Arc<dyn Meter>,
    disk_read_bytes: Arc<dyn Meter>,
    disk_read_bytes_counter: Arc<dyn Counter>,
    disk_writes: Arc<dyn Meter>,
    disk_write_bytes: Arc<dyn Meter>,
    disk_write_bytes_counter: Arc<dyn Counter>,
    i: u64,
}

impl ProcessCollector {
    /// Registers the `system/...` metrics in the default registry.
    pub fn new(refresh: Duration) -> ProcessCollector {
        let r = None;
        // Registered like Go does, even though only some are fed on this platform.
        let _ = get_or_register_meter("system/memory/pauses", r);
        let _ = get_or_register_meter("system/memory/allocs", r);
        let _ = get_or_register_meter("system/memory/frees", r);
        ProcessCollector {
            refresh_freq: refresh.as_secs() as i64,
            cpu: [CpuStats::default(); 2],
            disk: [DiskStats::default(); 2],
            cpu_sys_load: get_or_register_gauge("system/cpu/sysload", r),
            cpu_sys_wait: get_or_register_gauge("system/cpu/syswait", r),
            cpu_proc_load: get_or_register_gauge("system/cpu/procload", r),
            cpu_threads: get_or_register_gauge("system/cpu/threads", r),
            cpu_goroutines: get_or_register_gauge("system/cpu/goroutines", r),
            mem_held: get_or_register_gauge("system/memory/held", r),
            mem_used: get_or_register_gauge("system/memory/used", r),
            disk_reads: get_or_register_meter("system/disk/readcount", r),
            disk_read_bytes: get_or_register_meter("system/disk/readdata", r),
            disk_read_bytes_counter: get_or_register_counter("system/disk/readbytes", r),
            disk_writes: get_or_register_meter("system/disk/writecount", r),
            disk_write_bytes: get_or_register_meter("system/disk/writedata", r),
            disk_write_bytes_counter: get_or_register_counter("system/disk/writebytes", r),
            i: 1,
        }
    }

    /// One iteration of Go's loop body (without the sleep).
    pub fn step(&mut self) {
        let i = self.i;
        self.i += 1;
        let location1 = (i % 2) as usize;
        let location2 = ((i - 1) % 2) as usize;
        let div = if self.refresh_freq == 0 { 1 } else { self.refresh_freq };

        let mut cpu = self.cpu[location1];
        read_cpu_stats(&mut cpu);
        self.cpu[location1] = cpu;
        self.cpu_sys_load.update((self.cpu[location1].global_time - self.cpu[location2].global_time) / div);
        self.cpu_sys_wait.update((self.cpu[location1].global_wait - self.cpu[location2].global_wait) / div);
        self.cpu_proc_load.update((self.cpu[location1].local_time - self.cpu[location2].local_time) / div);
        self.cpu_threads.update(thread_count());
        self.cpu_goroutines.update(thread_count());

        // No Go heap: held and used both follow the resident set.
        let rss = process_rss_bytes();
        self.mem_held.update(rss);
        self.mem_used.update(rss);

        let mut disk = self.disk[location1];
        if read_disk_stats(&mut disk).is_ok() {
            self.disk[location1] = disk;
            let (a, b) = (self.disk[location1], self.disk[location2]);
            self.disk_reads.mark(a.read_count - b.read_count);
            self.disk_read_bytes.mark(a.read_bytes - b.read_bytes);
            self.disk_writes.mark(a.write_count - b.write_count);
            self.disk_write_bytes.mark(a.write_bytes - b.write_bytes);
            self.disk_read_bytes_counter.inc(a.read_bytes - b.read_bytes);
            self.disk_write_bytes_counter.inc(a.write_bytes - b.write_bytes);
        }
    }
}

/// Go `CollectProcessMetrics`: periodically gathers process statistics into the default
/// registry; returns immediately when metrics are disabled, otherwise loops forever.
pub fn collect_process_metrics(refresh: Duration) {
    if !enabled() {
        return;
    }
    let mut c = ProcessCollector::new(refresh);
    loop {
        c.step();
        std::thread::sleep(refresh);
    }
}

// ---------------------------------------------------------------------------------------
// runtime.go
// ---------------------------------------------------------------------------------------

struct RuntimeMetrics {
    gauges: Vec<(&'static str, Arc<dyn Gauge>)>,
    gcc: Arc<dyn GaugeFloat64>,
    pause: Arc<dyn Histogram>,
    read_mem_stats: Arc<dyn Timer>,
}

fn runtime_metrics() -> &'static Mutex<Option<RuntimeMetrics>> {
    static M: OnceLock<Mutex<Option<RuntimeMetrics>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(None))
}

const MEMSTAT_GAUGES: [&str; 25] = [
    "Alloc", "BuckHashSys", "DebugGC", "EnableGC", "Frees", "HeapAlloc", "HeapIdle", "HeapInuse", "HeapObjects", "HeapReleased", "HeapSys", "LastGC", "Lookups", "Mallocs",
    "MCacheInuse", "MCacheSys", "MSpanInuse", "MSpanSys", "NextGC", "NumGC", "PauseTotalNs", "StackInuse", "StackSys", "Sys", "TotalAlloc",
];

/// Go `RegisterRuntimeMemStats`: creates and registers the `runtime.*` metrics.
pub fn register_runtime_mem_stats(r: &dyn Registry) {
    let mut gauges = Vec::new();
    for n in MEMSTAT_GAUGES {
        gauges.push((n, new_gauge()));
    }
    let gcc = new_gauge_float64();
    let pause = new_histogram(ExpDecaySample::new(1028, 0.015));
    let read = new_timer();
    for (n, g) in &gauges {
        let _ = r.register(&format!("runtime.MemStats.{n}"), Metric::Gauge(g.clone()));
    }
    let _ = r.register("runtime.MemStats.GCCPUFraction", Metric::GaugeFloat64(gcc.clone()));
    let _ = r.register("runtime.MemStats.PauseNs", Metric::Histogram(pause.clone()));
    let ncgo = new_gauge();
    let ngo = new_gauge();
    let nth = new_gauge();
    let _ = r.register("runtime.NumCgoCall", Metric::Gauge(ncgo.clone()));
    let _ = r.register("runtime.NumGoroutine", Metric::Gauge(ngo.clone()));
    let _ = r.register("runtime.NumThread", Metric::Gauge(nth.clone()));
    let _ = r.register("runtime.ReadMemStats", Metric::Timer(read.clone()));
    gauges.push(("NumCgoCall", ncgo));
    gauges.push(("NumGoroutine", ngo));
    gauges.push(("NumThread", nth));
    *runtime_metrics().lock().unwrap_or_else(|e| e.into_inner()) = Some(RuntimeMetrics { gauges, gcc, pause, read_mem_stats: read });
}

/// Go `CaptureRuntimeMemStatsOnce`: updates the gauges registered by
/// [`register_runtime_mem_stats`] using the mapping in the module documentation.
pub fn capture_runtime_mem_stats_once(_r: &dyn Registry) {
    let t = Instant::now();
    let rss = process_rss_bytes();
    let threads = thread_count();
    if let Some(m) = runtime_metrics().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        m.read_mem_stats.update_since(t);
        for (n, g) in &m.gauges {
            let v = match *n {
                "Alloc" | "HeapAlloc" | "HeapInuse" | "Sys" | "HeapSys" | "TotalAlloc" => rss,
                "EnableGC" => 0,
                "NumGoroutine" | "NumThread" => threads,
                _ => 0,
            };
            g.update(v);
        }
        m.gcc.update(0.0);
        let _ = &m.pause;
    }
}

/// Go `CaptureRuntimeMemStats`: captures every `d` forever.
pub fn capture_runtime_mem_stats(r: &dyn Registry, d: Duration) {
    loop {
        std::thread::sleep(d);
        capture_runtime_mem_stats_once(r);
    }
}

/// Go `RegisterDebugGCStats`: registers the `debug.GCStats.*` metrics (always zero here).
pub fn register_debug_gc_stats(r: &dyn Registry) {
    let _ = r.register("debug.GCStats.LastGC", Metric::Gauge(new_gauge()));
    let _ = r.register("debug.GCStats.NumGC", Metric::Gauge(new_gauge()));
    let _ = r.register("debug.GCStats.Pause", Metric::Histogram(new_histogram(ExpDecaySample::new(1028, 0.015))));
    let _ = r.register("debug.GCStats.PauseTotal", Metric::Gauge(new_gauge()));
    let _ = r.register("debug.ReadGCStats", Metric::Timer(new_timer()));
}

/// Go `CaptureDebugGCStatsOnce`: nothing to read without a Go GC.
pub fn capture_debug_gc_stats_once(_r: &dyn Registry) {}

#[allow(dead_code)]
fn _default() -> &'static Arc<dyn Registry> {
    default_registry()
}
