//! Go `leveldb.Database.meter`: every 3 s the database statistics are read and exported through the metrics
//! `<namespace>disk/read|write|size` and `<namespace>compact/*` (the node's Grafana dashboard reads the first three).
//! The statistics are those of the vendored LevelDB (`leveldb.stats` in goleveldb's layout, `leveldb.compcount`,
//! `leveldb.writedelay`) and of the counting env of the shim for `leveldb.iostats` (bytes read from and written to
//! files), so the numbers are those of Go's meter for the same activity, up to the engines' own differences.

use std::sync::{Arc, Weak};
use std::time::Duration;

use quorum_metrics::{new_registered_gauge, new_registered_meter, Gauge, Meter};

use super::{LevelDb, Shared};
use crate::Stater;

/// Go `metricsGatheringInterval`.
const REFRESH: Duration = Duration::from_secs(3);

struct Meters {
    comp_time: Arc<dyn Meter>,
    comp_read: Arc<dyn Meter>,
    comp_write: Arc<dyn Meter>,
    write_delay: Arc<dyn Meter>,
    write_delay_n: Arc<dyn Meter>,
    disk_size: Arc<dyn Gauge>,
    disk_read: Arc<dyn Meter>,
    disk_write: Arc<dyn Meter>,
    mem_comp: Arc<dyn Gauge>,
    level0_comp: Arc<dyn Gauge>,
    nonlevel0_comp: Arc<dyn Gauge>,
    seek_comp: Arc<dyn Gauge>,
}

impl Meters {
    fn register(ns: &str) -> Meters {
        let n = |s: &str| format!("{ns}{s}");
        Meters {
            comp_time: new_registered_meter(&n("compact/time"), None),
            comp_read: new_registered_meter(&n("compact/input"), None),
            comp_write: new_registered_meter(&n("compact/output"), None),
            disk_size: new_registered_gauge(&n("disk/size"), None),
            disk_read: new_registered_meter(&n("disk/read"), None),
            disk_write: new_registered_meter(&n("disk/write"), None),
            write_delay: new_registered_meter(&n("compact/writedelay/duration"), None),
            write_delay_n: new_registered_meter(&n("compact/writedelay/counter"), None),
            mem_comp: new_registered_gauge(&n("compact/memory"), None),
            level0_comp: new_registered_gauge(&n("compact/level0"), None),
            nonlevel0_comp: new_registered_gauge(&n("compact/nonlevel0"), None),
            seek_comp: new_registered_gauge(&n("compact/seek"), None),
        }
    }
}

/// Registers the metrics of `namespace` and starts the thread that refreshes them until the database is closed or dropped.
pub(super) fn start(db: &LevelDb, namespace: &str) {
    let m = Meters::register(namespace);
    let weak: Weak<Shared> = Arc::downgrade(&db.shared);
    let path = db.path.clone();
    let _ = std::thread::Builder::new().name("ldb-meter".into()).spawn(move || run(weak, path, m));
}

fn run(weak: Weak<Shared>, path: Arc<std::path::PathBuf>, m: Meters) {
    // [size(MB), time(s), read(MB), write(MB)] of the compaction table, of this and the previous round
    let mut compactions = [[0f64; 4]; 2];
    let mut iostats = [0f64; 2];
    let mut delaystats = [0i64; 2];
    let mut i = 1usize;
    loop {
        // sleep in short steps so that a closed database ends the thread soon
        let mut waited = Duration::ZERO;
        while waited < REFRESH {
            std::thread::sleep(Duration::from_millis(100));
            waited += Duration::from_millis(100);
            match weak.upgrade() {
                None => return,
                Some(s) if s.slot.read().unwrap().is_none() => return,
                _ => {}
            }
        }
        let Some(shared) = weak.upgrade() else { return };
        let db = LevelDb { shared, path: path.clone() };
        if refresh(&db, &m, i, &mut compactions, &mut iostats, &mut delaystats).is_err() {
            return;
        }
        i += 1;
    }
}

/// One round of Go's loop body; an error ends the loop like Go's `merr`.
fn refresh(
    db: &LevelDb,
    m: &Meters,
    i: usize,
    compactions: &mut [[f64; 4]; 2],
    iostats: &mut [f64; 2],
    delaystats: &mut [i64; 2],
) -> Result<(), String> {
    let stats = db.stat("leveldb.stats").map_err(|e| e.to_string())?;
    // Find the compaction table, skip the header
    let mut lines: Vec<&str> = stats.split('\n').collect();
    while !lines.is_empty() && lines[0].trim() != "Compactions" {
        lines.remove(0);
    }
    if lines.len() <= 3 {
        return Err("compaction leveldbTable not found".into());
    }
    let lines = &lines[3..];
    let (cur, prev) = (i % 2, (i + 1) % 2);
    compactions[cur] = [0.0; 4];
    for line in lines {
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() != 6 {
            break;
        }
        for (idx, counter) in parts[2..].iter().enumerate() {
            match counter.trim().parse::<f64>() {
                Ok(v) => compactions[cur][idx] += v,
                Err(e) => return Err(e.to_string()),
            }
        }
    }
    // Update all the requested meters
    m.disk_size.update((compactions[cur][0] * 1024.0 * 1024.0) as i64);
    m.comp_time.mark(((compactions[cur][1] - compactions[prev][1]) * 1e9) as i64);
    m.comp_read.mark(((compactions[cur][2] - compactions[prev][2]) * 1024.0 * 1024.0) as i64);
    m.comp_write.mark(((compactions[cur][3] - compactions[prev][3]) * 1024.0 * 1024.0) as i64);

    // Retrieve the write delay statistic: "DelayN:%d Delay:%s Paused:%t"
    let wd = db.stat("leveldb.writedelay").map_err(|e| e.to_string())?;
    let (delay_n, delay_ns) = parse_write_delay(&wd).ok_or_else(|| "write delay statistic not found".to_string())?;
    m.write_delay_n.mark(delay_n - delaystats[0]);
    m.write_delay.mark(delay_ns - delaystats[1]);
    delaystats[0] = delay_n;
    delaystats[1] = delay_ns;

    // Retrieve the database iostats.
    let io = db.stat("leveldb.iostats").map_err(|e| e.to_string())?;
    let (n_read, n_write) = parse_iostats(&io).ok_or_else(|| format!("bad syntax of ioStats {io}"))?;
    m.disk_read.mark(((n_read - iostats[0]) * 1024.0 * 1024.0) as i64);
    m.disk_write.mark(((n_write - iostats[1]) * 1024.0 * 1024.0) as i64);
    iostats[0] = n_read;
    iostats[1] = n_write;

    let cc = db.stat("leveldb.compcount").map_err(|e| e.to_string())?;
    let counts = parse_comp_count(&cc).ok_or_else(|| "bad syntax of compcount".to_string())?;
    m.mem_comp.update(counts[0] as i64);
    m.level0_comp.update(counts[1] as i64);
    m.nonlevel0_comp.update(counts[2] as i64);
    m.seek_comp.update(counts[3] as i64);
    Ok(())
}

fn parse_write_delay(s: &str) -> Option<(i64, i64)> {
    // "DelayN:%d Delay:<n>ns Paused:%t"
    let mut n = None;
    let mut d = None;
    for part in s.split_whitespace() {
        if let Some(v) = part.strip_prefix("DelayN:") {
            n = v.parse::<i64>().ok();
        } else if let Some(v) = part.strip_prefix("Delay:") {
            d = v.strip_suffix("ns").and_then(|x| x.parse::<i64>().ok());
        }
    }
    Some((n?, d?))
}

fn parse_iostats(s: &str) -> Option<(f64, f64)> {
    let mut it = s.split(' ');
    let r = it.next()?.strip_prefix("Read(MB):")?.parse::<f64>().ok()?;
    let w = it.next()?.strip_prefix("Write(MB):")?.parse::<f64>().ok()?;
    Some((r, w))
}

fn parse_comp_count(s: &str) -> Option<[u32; 4]> {
    let mut out = [0u32; 4];
    for part in s.split_whitespace() {
        let (k, v) = part.split_once(':')?;
        let idx = match k {
            "MemComp" => 0,
            "Level0Comp" => 1,
            "NonLevel0Comp" => 2,
            "SeekComp" => 3,
            _ => continue,
        };
        out[idx] = v.parse().ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_property_texts() {
        assert_eq!(parse_write_delay("DelayN:3 Delay:1500ns Paused:false"), Some((3, 1500)));
        assert_eq!(parse_iostats("Read(MB):1.50000 Write(MB):0.25000"), Some((1.5, 0.25)));
        assert_eq!(parse_comp_count("MemComp:1 Level0Comp:2 NonLevel0Comp:3 SeekComp:4"), Some([1, 2, 3, 4]));
        assert_eq!(parse_iostats("garbage"), None);
    }
}
