//! PC/SC transport over the system smartcard service (the `pcsc` crate), replacing
//! `go-libpcsclite`. Enabled by the `pcsc` cargo feature. Never exercised against hardware.

use super::{Card, PcscContext};
use std::ffi::CString;

/// A system-scope PC/SC context.
pub struct SystemContext {
    ctx: pcsc::Context,
}

impl SystemContext {
    /// Go `pcsc.EstablishContext(daemonPath, pcsc.ScopeSystem)`; the platform service is used
    /// instead of a daemon socket path.
    pub fn establish() -> Result<SystemContext, String> {
        pcsc::Context::establish(pcsc::Scope::System).map(|ctx| SystemContext { ctx }).map_err(|e| e.to_string())
    }
}

struct PcscCard {
    card: Option<pcsc::Card>,
}

impl Card for PcscCard {
    fn transmit(&mut self, apdu: &[u8]) -> Result<Vec<u8>, String> {
        let card = self.card.as_ref().ok_or_else(|| "card disconnected".to_string())?;
        let mut buf = vec![0u8; pcsc::MAX_BUFFER_SIZE_EXTENDED];
        card.transmit(apdu, &mut buf).map(|r| r.to_vec()).map_err(|e| e.to_string())
    }

    fn disconnect(&mut self) -> Result<(), String> {
        match self.card.take() {
            Some(c) => c.disconnect(pcsc::Disposition::LeaveCard).map_err(|(_, e)| e.to_string()),
            None => Ok(()),
        }
    }
}

impl PcscContext for SystemContext {
    fn list_readers(&self) -> Result<Vec<String>, String> {
        match self.ctx.list_readers_owned() {
            Ok(r) => Ok(r.into_iter().map(|c| c.to_string_lossy().into_owned()).collect()),
            // go-libpcsclite's text for "no readers", which the hub filters out
            Err(pcsc::Error::NoReadersAvailable) => Err("scard: Cannot find a smart card reader.".into()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn connect(&self, reader: &str) -> Result<Box<dyn Card>, String> {
        let name = CString::new(reader).map_err(|e| e.to_string())?;
        let card = self.ctx.connect(&name, pcsc::ShareMode::Shared, pcsc::Protocols::ANY).map_err(|e| e.to_string())?;
        Ok(Box::new(PcscCard { card: Some(card) }))
    }
}
