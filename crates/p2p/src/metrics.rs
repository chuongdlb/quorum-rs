//! Port of `p2p/metrics.go`: traffic meters and the metered connection. The traits below are
//! the slice of the metrics API p2p uses. Unless a factory is installed with
//! [`set_meter_factory`], they are backed by `quorum-metrics`' default registry exactly like
//! Go (`metrics.GetOrRegisterMeter(name, nil)`), and cost nothing while `metrics.Enabled` is
//! false.

use std::sync::{Arc, OnceLock};

pub const INGRESS_METER_NAME: &str = "p2p/ingress";
pub const EGRESS_METER_NAME: &str = "p2p/egress";

/// Go `metrics.Meter` (only the `Mark` operation is used by p2p).
pub trait Meter: Send + Sync {
    fn mark(&self, n: i64);
}

/// Go `metrics.Gauge`.
pub trait Gauge: Send + Sync {
    fn inc(&self, n: i64);
    fn dec(&self, n: i64);
    /// Go `Gauge.Update`: sets the value.
    fn update(&self, v: i64);
}

/// Go `metrics.Histogram` (only `Update` is used by p2p).
pub trait Histogram: Send + Sync {
    fn update(&self, v: i64);
}

struct Noop;
impl Histogram for Noop {
    fn update(&self, _v: i64) {}
}
impl Meter for Noop {
    fn mark(&self, _n: i64) {}
}
impl Gauge for Noop {
    fn inc(&self, _n: i64) {}
    fn dec(&self, _n: i64) {}
    fn update(&self, _v: i64) {}
}

/// Provides meters by name (`metrics.GetOrRegisterMeter`).
pub trait MeterFactory: Send + Sync {
    fn meter(&self, name: &str) -> Arc<dyn Meter>;
    fn gauge(&self, name: &str) -> Arc<dyn Gauge>;
    /// `metrics.GetOrRegisterHistogramLazy` with a resetting exponentially decaying sample
    /// (1028 reservoir, alpha 0.015), the sampler `p2p/tracker` uses.
    fn histogram(&self, _name: &str) -> Arc<dyn Histogram> {
        Arc::new(Noop)
    }
}

static FACTORY: OnceLock<Arc<dyn MeterFactory>> = OnceLock::new();

/// Implements the p2p meter traits with `quorum-metrics` objects.
struct QMeter(Arc<dyn quorum_metrics::Meter>);
impl Meter for QMeter {
    fn mark(&self, n: i64) {
        self.0.mark(n)
    }
}
struct QGauge(Arc<dyn quorum_metrics::Gauge>);
impl Gauge for QGauge {
    fn inc(&self, n: i64) {
        self.0.inc(n)
    }
    fn dec(&self, n: i64) {
        self.0.dec(n)
    }
    fn update(&self, v: i64) {
        self.0.update(v)
    }
}
struct QHistogram(Arc<dyn quorum_metrics::Histogram>);
impl Histogram for QHistogram {
    fn update(&self, v: i64) {
        self.0.update(v)
    }
}

/// A [`MeterFactory`] over a `quorum-metrics` registry (`None` is the default registry).
pub struct RegistryFactory {
    registry: Option<Arc<dyn quorum_metrics::Registry>>,
}

impl RegistryFactory {
    pub fn new(registry: Option<Arc<dyn quorum_metrics::Registry>>) -> RegistryFactory {
        RegistryFactory { registry }
    }
}

impl MeterFactory for RegistryFactory {
    fn meter(&self, name: &str) -> Arc<dyn Meter> {
        Arc::new(QMeter(quorum_metrics::get_or_register_meter(name, self.registry.as_deref())))
    }
    fn gauge(&self, name: &str) -> Arc<dyn Gauge> {
        Arc::new(QGauge(quorum_metrics::get_or_register_gauge(name, self.registry.as_deref())))
    }
    fn histogram(&self, name: &str) -> Arc<dyn Histogram> {
        // metrics.GetOrRegisterHistogramLazy(name, nil, func() Sample { return ResettingSample(NewExpDecaySample(1028, 0.015)) })
        Arc::new(QHistogram(quorum_metrics::get_or_register_histogram_lazy(name, self.registry.as_deref(), || {
            quorum_metrics::resetting_sample(quorum_metrics::ExpDecaySample::new(1028, 0.015))
        })))
    }
}

fn default_factory() -> &'static RegistryFactory {
    static F: OnceLock<RegistryFactory> = OnceLock::new();
    F.get_or_init(|| RegistryFactory::new(None))
}

/// Installs a metrics backend; may be called once. Returns false if one is already set.
pub fn set_meter_factory(f: Arc<dyn MeterFactory>) -> bool {
    FACTORY.set(f).is_ok()
}

/// Go `metrics.Enabled`: true once a factory is installed or `quorum-metrics` is enabled.
pub fn enabled() -> bool {
    FACTORY.get().is_some() || quorum_metrics::enabled()
}

pub fn meter(name: &str) -> Arc<dyn Meter> {
    match FACTORY.get() {
        Some(f) => f.meter(name),
        None if quorum_metrics::enabled() => default_factory().meter(name),
        None => Arc::new(Noop),
    }
}

pub fn gauge(name: &str) -> Arc<dyn Gauge> {
    match FACTORY.get() {
        Some(f) => f.gauge(name),
        None if quorum_metrics::enabled() => default_factory().gauge(name),
        None => Arc::new(Noop),
    }
}

pub fn histogram(name: &str) -> Arc<dyn Histogram> {
    match FACTORY.get() {
        Some(f) => f.histogram(name),
        None if quorum_metrics::enabled() => default_factory().histogram(name),
        None => Arc::new(Noop),
    }
}

// ---------------------------------------------------------------------------------------
// meteredConn
// ---------------------------------------------------------------------------------------

/// Go `ingressConnectMeter` name.
pub const INGRESS_CONNECT_METER_NAME: &str = "p2p/serves";
/// Go `egressConnectMeter` name.
pub const EGRESS_CONNECT_METER_NAME: &str = "p2p/dials";
/// Go `activePeerGauge` name.
pub const ACTIVE_PEER_GAUGE_NAME: &str = "p2p/peers";
/// Go `HandleHistName`.
pub const HANDLE_HIST_NAME: &str = "p2p/handle";

use crate::conn::NetConn;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// Go `meteredConn`: counts the bytes read and written and tracks the number of open
/// connections.
pub struct MeteredStream {
    inner: crate::transport::BoxStream,
    ingress: Arc<dyn Meter>,
    egress: Arc<dyn Meter>,
    active: Arc<dyn Gauge>,
    closed: bool,
}

impl MeteredStream {
    fn close_once(&mut self) {
        if !self.closed {
            self.closed = true;
            self.active.dec(1);
        }
    }
}

impl AsyncRead for MeteredStream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(_) = &r {
            // Go marks n (0 on error) after every Read.
            let n = buf.filled().len() - before;
            self.ingress.mark(n as i64);
        }
        r
    }
}

impl AsyncWrite for MeteredStream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<std::io::Result<usize>> {
        let r = Pin::new(&mut self.inner).poll_write(cx, data);
        if let Poll::Ready(res) = &r {
            self.egress.mark(*res.as_ref().unwrap_or(&0) as i64);
        }
        r
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let r = Pin::new(&mut self.inner).poll_shutdown(cx);
        if let Poll::Ready(Ok(())) = &r {
            // Go decrements the gauge when Close returns nil.
            self.close_once();
        }
        r
    }
}

impl Drop for MeteredStream {
    fn drop(&mut self) {
        self.close_once();
    }
}

/// Go `newMeteredConn`: wraps `conn` so traffic is metered, bumping the ingress or egress
/// connect meter and the active peer gauge. Returns `conn` unchanged when metrics are off.
pub fn new_metered_conn(conn: NetConn, ingress: bool) -> NetConn {
    if !enabled() {
        return conn;
    }
    if ingress {
        meter(INGRESS_CONNECT_METER_NAME).mark(1);
    } else {
        meter(EGRESS_CONNECT_METER_NAME).mark(1);
    }
    let active = gauge(ACTIVE_PEER_GAUGE_NAME);
    active.inc(1);
    let NetConn { stream, local, remote } = conn;
    NetConn { stream: Box::new(MeteredStream { inner: stream, ingress: meter(INGRESS_METER_NAME), egress: meter(EGRESS_METER_NAME), active, closed: false }), local, remote }
}
