//! Port of `eth/protocols/snap/discovery.go`: the `snap` ENR entry.

use quorum_p2p::enr::Entry;
use quorum_rlp::{Decodable, ListDecoder};

/// Go `enrEntry`: the ENR entry which advertises `snap` protocol on the discovery. Additional
/// fields are ignored (forward compatibility).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnrEntry {
    pub rest: Vec<Vec<u8>>,
}

impl Entry for EnrEntry {
    /// Go `ENRKey`.
    fn enr_key(&self) -> String {
        "snap".to_string()
    }

    fn encode_value(&self) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        quorum_rlp::encode_list(&mut out, |o| {
            for r in &self.rest {
                o.extend_from_slice(r);
            }
        });
        Ok(out)
    }

    fn decode_value(&mut self, raw: &[u8]) -> Result<(), String> {
        let mut buf = raw;
        let mut l = ListDecoder::new(&mut buf).map_err(|e| e.to_string())?;
        let mut rest = Vec::new();
        while !l.is_empty() {
            let r = quorum_rlp::RawValue::rlp_decode(l.buf()).map_err(|e| e.to_string())?;
            rest.push(r.0);
        }
        self.rest = rest;
        Ok(())
    }
}
