use quorum_common::duration::Duration;
use quorum_common::mclock::{AbsTime, Clock, System};
use std::collections::HashMap;
use std::sync::Arc;

/// Go `netutil.IPTracker`: predicts the external endpoint, i.e. the IP address and port of
/// the local host as seen by other nodes on the network.
pub struct IPTracker {
    window: Duration,
    contact_window: Duration,
    min_statements: usize,
    clock: Arc<dyn Clock>,
    statements: HashMap<String, IpStatement>,
    contact: HashMap<String, AbsTime>,
    last_statement_gc: AbsTime,
    last_contact_gc: AbsTime,
}

struct IpStatement {
    endpoint: String,
    time: AbsTime,
}

impl IPTracker {
    /// Go `NewIPTracker`.
    pub fn new(window: Duration, contact_window: Duration, min_statements: usize) -> IPTracker {
        IPTracker {
            window,
            contact_window,
            min_statements,
            clock: Arc::new(System),
            statements: HashMap::new(),
            contact: HashMap::new(),
            last_statement_gc: AbsTime(0),
            last_contact_gc: AbsTime(0),
        }
    }

    /// Replaces the clock (Go tests assign the unexported `clock` field).
    pub fn set_clock(&mut self, clock: Arc<dyn Clock>) {
        self.clock = clock;
    }

    /// Go `PredictFullConeNAT`.
    pub fn predict_full_cone_nat(&mut self) -> bool {
        let now = self.clock.now();
        self.gc_contact(now);
        self.gc_statements(now);
        for (host, st) in &self.statements {
            match self.contact.get(host) {
                Some(c) if *c <= st.time => {}
                _ => return true,
            }
        }
        false
    }

    /// Go `PredictEndpoint`: the endpoint reported most often, or `""` when no endpoint was
    /// reported at least `min_statements` times.
    pub fn predict_endpoint(&mut self) -> String {
        let now = self.clock.now();
        self.gc_statements(now);
        let mut counts: HashMap<&str, usize> = HashMap::new();
        let (mut maxcount, mut max) = (0usize, "");
        for s in self.statements.values() {
            let c = counts.get(s.endpoint.as_str()).copied().unwrap_or(0) + 1;
            counts.insert(&s.endpoint, c);
            if c > maxcount && c >= self.min_statements {
                maxcount = c;
                max = &s.endpoint;
            }
        }
        max.to_string()
    }

    /// Go `AddStatement`: records that `host` reported our endpoint as `endpoint`.
    pub fn add_statement(&mut self, host: &str, endpoint: &str) {
        let now = self.clock.now();
        self.statements.insert(host.to_string(), IpStatement { endpoint: endpoint.to_string(), time: now });
        if now.sub(self.last_statement_gc) >= self.window {
            self.gc_statements(now);
        }
    }

    /// Go `AddContact`: records that a packet was sent to `host`.
    pub fn add_contact(&mut self, host: &str) {
        let now = self.clock.now();
        self.contact.insert(host.to_string(), now);
        if now.sub(self.last_contact_gc) >= self.contact_window {
            self.gc_contact(now);
        }
    }

    fn gc_statements(&mut self, now: AbsTime) {
        self.last_statement_gc = now;
        let cutoff = now.add(Duration(-self.window.0));
        self.statements.retain(|_, s| s.time >= cutoff);
    }

    fn gc_contact(&mut self, now: AbsTime) {
        self.last_contact_gc = now;
        let cutoff = now.add(Duration(-self.contact_window.0));
        self.contact.retain(|_, ct| *ct >= cutoff);
    }

    /// Number of tracked contacts (Go tests read `len(it.contact)`).
    pub fn contact_len(&self) -> usize {
        self.contact.len()
    }

    /// Number of tracked statements (Go tests read `len(it.statements)`).
    pub fn statements_len(&self) -> usize {
        self.statements.len()
    }
}
