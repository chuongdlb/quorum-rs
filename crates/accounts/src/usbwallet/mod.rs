//! Port of `accounts/usbwallet`: Ledger and Trezor hardware wallets over USB HID.
//!
//! The Go package talks to `github.com/karalabe/usb`; here the transport is the small
//! [`UsbBackend`]/[`UsbDevice`] trait pair so the protocol logic (Ledger APDUs, Trezor
//! protobuf framing, the wallet state machine and the hub) is testable without hardware. A
//! `hidapi` based backend is available behind the off-by-default `hid` cargo feature. Nothing
//! in this module has been exercised against a physical Ledger or Trezor.

mod hub;
mod ledger;
mod trezor;
pub mod trezor_pb;
mod wallet;

#[cfg(test)]
mod tests;

#[cfg(feature = "hid")]
pub mod hid;

pub use hub::{Hub, LEDGER_SCHEME, TREZOR_SCHEME};
pub use ledger::LedgerDriver;
pub use trezor::{TrezorDriver, ERR_TREZOR_PASSPHRASE_NEEDED, ERR_TREZOR_PIN_NEEDED};
pub use wallet::{Driver, UsbWallet};

use std::io;
use std::sync::{Arc, Mutex};

/// Go `usb.DeviceInfo`: the identifying data of an enumerated USB device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    pub path: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub usage_page: u16,
    pub interface: i32,
}

/// Go `usb.Device` (an `io.ReadWriter` plus `Close`).
pub trait UsbDevice: Send {
    /// Reads one report into `buf`, returning the number of bytes read.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    fn write(&mut self, buf: &[u8]) -> io::Result<usize>;
    fn close(&mut self) -> io::Result<()>;
}

/// The transport the hub enumerates and opens devices through (Go `usb.Supported`,
/// `usb.Enumerate` and `DeviceInfo.Open`).
pub trait UsbBackend: Send + Sync {
    fn supported(&self) -> bool;
    /// `vendor_id`/`product_id` of 0 match any device.
    fn enumerate(&self, vendor_id: u16, product_id: u16) -> Result<Vec<DeviceInfo>, String>;
    fn open(&self, info: &DeviceInfo) -> io::Result<Box<dyn UsbDevice>>;
}

/// The device handle shared by the wallet and its driver.
pub type SharedDevice = Arc<Mutex<Box<dyn UsbDevice>>>;

/// Go `io.ReadFull` on a device.
pub(crate) fn read_full(dev: &mut dyn UsbDevice, buf: &mut [u8]) -> io::Result<()> {
    let mut n = 0;
    while n < buf.len() {
        let r = dev.read(&mut buf[n..])?;
        if r == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, if n == 0 { "EOF" } else { "unexpected EOF" }));
        }
        n += r;
    }
    Ok(())
}

pub(crate) fn io_error_text(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::UnexpectedEof if e.to_string() == "unexpected EOF" => "unexpected EOF".into(),
        io::ErrorKind::UnexpectedEof => "EOF".into(),
        _ => crate::error::go_io_error(e),
    }
}
