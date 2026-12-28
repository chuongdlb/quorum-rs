//! Port of `p2p/nat`: network address translation port mapping. The `Parse` string behaviour
//! is identical to Go; the NAT-PMP and UPnP clients are native implementations of the same
//! protocols (Go uses `go-nat-pmp` and `goupnp`).

mod natpmp;
mod natupnp;

use crate::netutil::ip_string;
use quorum_common::duration::Duration;
use std::net::IpAddr;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock};

/// Error type of the package; `Display` is the Go error text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}

/// Go `nat.Interface`: an abstract representation of NAT traversal options.
pub trait Interface: Send + Sync {
    /// Requests a new mapping. The `name` should be a human-readable description.
    fn add_mapping(&self, protocol: &str, extport: u16, intport: u16, name: &str, lifetime: Duration) -> Result<(), Error>;
    /// Removes a mapping.
    fn delete_mapping(&self, protocol: &str, extport: u16, intport: u16) -> Result<(), Error>;
    /// Returns the external address of the gateway.
    fn external_ip(&self) -> Result<IpAddr, Error>;
    /// Should return the name of the method (Go `String()`).
    fn string(&self) -> String;
    /// True for `ExtIP`, which never blocks (Go: `switch srv.NAT.(type) { case nat.ExtIP: }`).
    fn is_ext_ip(&self) -> bool {
        false
    }
}

/// Go `nat.Parse`: parses a NAT interface description. The following formats are currently
/// accepted. Note that mechanism names are not case-sensitive.
///
///	"" or "none"         return nil
///	"extip:77.12.33.4"   will assume the local machine is reachable on the given IP
///	"any"                uses the first auto-detected mechanism
///	"upnp"               uses the Universal Plug and Play protocol
///	"pmp"                uses NAT-PMP with an auto-detected gateway address
///	"pmp:192.168.0.1"    uses NAT-PMP with the given gateway address
pub fn parse(spec: &str) -> Result<Option<Arc<dyn Interface>>, Error> {
    let mut parts = spec.splitn(2, ':');
    let first = parts.next().unwrap_or("");
    let mech = first.to_lowercase();
    let mut ip: Option<IpAddr> = None;
    if let Some(p1) = parts.next() {
        match p1.parse::<IpAddr>() {
            Ok(i) => ip = Some(i),
            Err(_) => return Err(Error("invalid IP address".into())),
        }
    }
    match mech.as_str() {
        "" | "none" | "off" => Ok(None),
        "any" | "auto" | "on" => Ok(Some(any())),
        "extip" | "ip" => match ip {
            None => Err(Error("missing IP address".into())),
            Some(ip) => Ok(Some(Arc::new(ExtIP(ip)))),
        },
        "upnp" => Ok(Some(upnp())),
        "pmp" | "natpmp" | "nat-pmp" => Ok(Some(pmp(ip))),
        _ => Err(Error(format!("unknown mechanism {}", quorum_common::math::go_quote(first)))),
    }
}

/// Go `mapTimeout`.
const MAP_TIMEOUT: Duration = Duration(10 * 60 * 1_000_000_000);

/// Go `nat.Map`: adds a port mapping on m and keeps it alive until `c` is closed (its sender
/// dropped or a message sent). This function is typically invoked in its own thread.
pub fn map(m: &dyn Interface, c: Receiver<()>, protocol: &str, extport: u16, intport: u16, name: &str) {
    map_with_ready(m, c, protocol, extport, intport, name, None)
}

/// Like `map`, but when `ready` is given it is notified once the first mapping attempt has
/// been made and its log line written. Go's `nat.Map` is a goroutine, so a caller that needs
/// the mapping log to precede later start-up logs for a non-blocking interface (`extip:`)
/// can wait on the notification instead of racing a newly spawned thread.
pub fn map_with_ready(
    m: &dyn Interface,
    c: Receiver<()>,
    protocol: &str,
    extport: u16,
    intport: u16,
    name: &str,
    ready: Option<std::sync::mpsc::Sender<()>>,
) {
    let ctx: [(&str, crate::log::LogVal); 4] = [
        ("proto", protocol.into()),
        ("extport", crate::log::LogVal::int(extport as i64)),
        ("intport", crate::log::LogVal::int(intport as i64)),
        ("interface", m.string().into()),
    ];
    let refresh = MAP_TIMEOUT.to_std().unwrap();
    match m.add_mapping(protocol, extport, intport, name, MAP_TIMEOUT) {
        Err(e) => {
            let mut c2 = ctx.to_vec();
            c2.push(("err", e.to_string().into()));
            crate::log::debug_v("Couldn't add port mapping", &c2)
        }
        Ok(()) => crate::log::info_v("Mapped network port", &ctx),
    }
    if let Some(ready) = ready {
        let _ = ready.send(());
    }
    loop {
        match c.recv_timeout(refresh) {
            Ok(()) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                crate::log::trace_v("Refreshing port mapping", &ctx);
                if let Err(e) = m.add_mapping(protocol, extport, intport, name, MAP_TIMEOUT) {
                    let mut c2 = ctx.to_vec();
                    c2.push(("err", e.to_string().into()));
                    crate::log::debug_v("Couldn't add port mapping", &c2)
                }
            }
        }
    }
    crate::log::debug_v("Deleting port mapping", &ctx);
    let _ = m.delete_mapping(protocol, extport, intport);
}

/// Go `nat.ExtIP`: assumes that the local machine is reachable on the given external IP
/// address, and that any required ports were mapped manually. Mapping operations will not
/// return an error but won't actually do anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtIP(pub IpAddr);

impl Interface for ExtIP {
    fn is_ext_ip(&self) -> bool {
        true
    }
    fn external_ip(&self) -> Result<IpAddr, Error> {
        Ok(self.0)
    }
    fn string(&self) -> String {
        format!("ExtIP({})", ip_string(&self.0))
    }
    fn add_mapping(&self, _: &str, _: u16, _: u16, _: &str, _: Duration) -> Result<(), Error> {
        Ok(())
    }
    fn delete_mapping(&self, _: &str, _: u16, _: u16) -> Result<(), Error> {
        Ok(())
    }
}

/// Go `nat.Any`: returns a port mapper that tries to discover any supported mechanism on the
/// local network.
pub fn any() -> Arc<dyn Interface> {
    startautodisc(
        "UPnP or NAT-PMP",
        Box::new(|| {
            let (tx, rx) = std::sync::mpsc::channel::<Option<Arc<dyn Interface>>>();
            let tx2 = tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(natupnp::discover_upnp());
            });
            std::thread::spawn(move || {
                let _ = tx2.send(natpmp::discover_pmp());
            });
            for _ in 0..2 {
                if let Ok(Some(c)) = rx.recv() {
                    return Some(c);
                }
            }
            None
        }),
    )
}

/// Go `nat.UPnP`: returns a port mapper that uses UPnP.
pub fn upnp() -> Arc<dyn Interface> {
    startautodisc("UPnP", Box::new(natupnp::discover_upnp))
}

/// Go `nat.PMP`: returns a port mapper that uses NAT-PMP. The provided gateway address
/// should be the IP of your router. If the given gateway address is `None`, PMP will attempt
/// to auto-discover the router.
pub fn pmp(gateway: Option<IpAddr>) -> Arc<dyn Interface> {
    match gateway {
        Some(gw) => Arc::new(natpmp::Pmp::new(gw)),
        None => startautodisc("NAT-PMP", Box::new(natpmp::discover_pmp)),
    }
}

type DoIt = Box<dyn FnOnce() -> Option<Arc<dyn Interface>> + Send>;

/// Go `autodisc`: wraps a mechanism that is discovered lazily on first use.
pub struct AutoDisc {
    what: String,
    doit: Mutex<Option<DoIt>>,
    found: OnceLock<Option<Arc<dyn Interface>>>,
}

/// Go `startautodisc`.
pub fn startautodisc(what: &str, doit: DoIt) -> Arc<AutoDisc> {
    Arc::new(AutoDisc { what: what.to_string(), doit: Mutex::new(Some(doit)), found: OnceLock::new() })
}

impl AutoDisc {
    fn wait(&self) -> Result<Arc<dyn Interface>, Error> {
        let f = self.found.get_or_init(|| {
            let d = self.doit.lock().unwrap().take();
            d.and_then(|f| f())
        });
        match f {
            Some(i) => Ok(i.clone()),
            None => Err(Error(format!("no {} router discovered", self.what))),
        }
    }
}

impl Interface for AutoDisc {
    fn add_mapping(&self, protocol: &str, extport: u16, intport: u16, name: &str, lifetime: Duration) -> Result<(), Error> {
        self.wait()?.add_mapping(protocol, extport, intport, name, lifetime)
    }
    fn delete_mapping(&self, protocol: &str, extport: u16, intport: u16) -> Result<(), Error> {
        self.wait()?.delete_mapping(protocol, extport, intport)
    }
    fn external_ip(&self) -> Result<IpAddr, Error> {
        self.wait()?.external_ip()
    }
    fn string(&self) -> String {
        match self.found.get() {
            Some(Some(i)) => i.string(),
            _ => self.what.clone(),
        }
    }
}

impl Interface for Arc<AutoDisc> {
    fn add_mapping(&self, p: &str, e: u16, i: u16, n: &str, l: Duration) -> Result<(), Error> {
        (**self).add_mapping(p, e, i, n, l)
    }
    fn delete_mapping(&self, p: &str, e: u16, i: u16) -> Result<(), Error> {
        (**self).delete_mapping(p, e, i)
    }
    fn external_ip(&self) -> Result<IpAddr, Error> {
        (**self).external_ip()
    }
    fn string(&self) -> String {
        (**self).string()
    }
}
