//! A [`UsbBackend`] on top of `hidapi` (the replacement for `github.com/karalabe/usb`),
//! available with the `hid` cargo feature. Not exercised against hardware: whether hidapi needs
//! a leading report-id byte on writes for these devices (karalabe/usb hides this) is untested.

use super::{DeviceInfo, UsbBackend, UsbDevice};
use std::io;
use std::sync::Mutex;

/// HID transport. `hidapi::HidApi` is not `Sync`, so it lives behind a mutex.
pub struct HidBackend {
    api: Mutex<hidapi::HidApi>,
}

impl HidBackend {
    pub fn new() -> Result<HidBackend, String> {
        hidapi::HidApi::new().map(|api| HidBackend { api: Mutex::new(api) }).map_err(|e| e.to_string())
    }
}

struct HidDevice(hidapi::HidDevice);

// hidapi devices are usable from the thread that owns them behind the wallet's comms lock
unsafe impl Send for HidDevice {}

impl UsbDevice for HidDevice {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf).map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))
    }
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf).map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))
    }
    fn close(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl UsbBackend for HidBackend {
    fn supported(&self) -> bool {
        true
    }

    fn enumerate(&self, vendor_id: u16, product_id: u16) -> Result<Vec<DeviceInfo>, String> {
        let mut api = self.api.lock().unwrap();
        api.refresh_devices().map_err(|e| e.to_string())?;
        Ok(api
            .device_list()
            .filter(|d| (vendor_id == 0 || d.vendor_id() == vendor_id) && (product_id == 0 || d.product_id() == product_id))
            .map(|d| DeviceInfo {
                path: d.path().to_string_lossy().into_owned(),
                vendor_id: d.vendor_id(),
                product_id: d.product_id(),
                usage_page: d.usage_page(),
                interface: d.interface_number(),
            })
            .collect())
    }

    fn open(&self, info: &DeviceInfo) -> io::Result<Box<dyn UsbDevice>> {
        let api = self.api.lock().unwrap();
        let path = std::ffi::CString::new(info.path.clone()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
        api.open_path(&path).map(|d| Box::new(HidDevice(d)) as Box<dyn UsbDevice>).map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))
    }
}
