//! Port of `accounts/scwallet`: the Keycard-style smartcard wallet.
//!
//! The Go package talks to the card through `go-libpcsclite`; here the PC/SC layer is the
//! small [`PcscContext`]/[`Card`] trait pair so the protocol (APDU framing, the secure channel,
//! pairing, the wallet state machine and the hub) is testable without hardware. A `pcsc` crate
//! based transport is available behind the off-by-default `pcsc` cargo feature. Nothing in
//! this module has been exercised against a physical smartcard.

mod apdu;
mod der;
mod derivation;
mod hub;
mod securechannel;
mod wallet;

#[cfg(test)]
mod tests;

#[cfg(feature = "pcsc")]
pub mod pcsc_card;

pub use apdu::{CommandApdu, ResponseApdu};
pub use hub::{Hub, SmartcardPairing, SCHEME};
pub use securechannel::SecureChannelSession;
pub use wallet::{
    ScWallet, DERIVATION_SIGNATURE_HASH, ERR_ALREADY_OPEN, ERR_PAIRING_PASSWORD_NEEDED, ERR_PIN_NEEDED, ERR_PIN_UNBLOCK_NEEDED, ERR_PUBKEY_MISMATCH,
};

use std::sync::{Arc, Mutex};

pub(crate) const CLA_ISO7816: u8 = 0;
pub(crate) const CLA_SC_WALLET: u8 = 0x80;
pub(crate) const INS_GET_RESPONSE: u8 = 0xC0;
pub(crate) const SW1_GET_RESPONSE: u8 = 0x61;
pub(crate) const SW1_OK: u8 = 0x90;

/// Go `pcsc.Card`: a connection to a smartcard.
pub trait Card: Send {
    /// Sends one raw APDU and returns the raw response (data followed by SW1 SW2).
    fn transmit(&mut self, apdu: &[u8]) -> Result<Vec<u8>, String>;
    /// Go `Disconnect(pcsc.LeaveCard)`.
    fn disconnect(&mut self) -> Result<(), String>;
}

/// Go `pcsc.Client`: a PC/SC context that lists readers and connects to cards.
pub trait PcscContext: Send + Sync {
    /// Go `ListReaders`; "scard: Cannot find a smart card reader." is the Go error text for
    /// "no readers", which the hub treats as an empty list.
    fn list_readers(&self) -> Result<Vec<String>, String>;
    fn connect(&self, reader: &str) -> Result<Box<dyn Card>, String>;
}

pub type SharedCard = Arc<Mutex<Box<dyn Card>>>;

/// Go `transmit`: sends an APDU to the smartcard and receives and decodes the response. It
/// follows GET RESPONSE (SW1 0x61) continuations and fails on anything but SW1 0x90.
pub(crate) fn transmit(card: &SharedCard, command: &CommandApdu) -> Result<ResponseApdu, String> {
    let data = command.serialize();
    let response_data = card.lock().unwrap().transmit(&data)?;
    let response = ResponseApdu::deserialize(&response_data)?;

    // Are we being asked to fetch the response separately?
    if response.sw1 == SW1_GET_RESPONSE && (command.cla != CLA_ISO7816 || command.ins != INS_GET_RESPONSE) {
        return transmit(card, &CommandApdu { cla: CLA_ISO7816, ins: INS_GET_RESPONSE, p1: 0, p2: 0, data: vec![], le: response.sw2 });
    }
    if response.sw1 != SW1_OK {
        return Err(format!(
            "unexpected insecure response status Cla=0x{:x}, Ins=0x{:x}, Sw=0x{:x}{:x}",
            command.cla, command.ins, response.sw1, response.sw2
        ));
    }
    Ok(response)
}
