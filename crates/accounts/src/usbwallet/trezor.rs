//! Port of `accounts/usbwallet/trezor.go`: the Trezor driver (protobuf over 64 byte HID
//! reports).

use super::trezor_pb::*;
use super::wallet::Driver;
use super::{io_error_text, read_full, SharedDevice};
use crate::error::Error;
use crate::hd::DerivationPath;
use prost::Message;
use quorum_common::{Address, U256};
use quorum_types::{EIP155Signer, HomesteadSigner, Signer, Transaction};
use std::sync::Mutex;

/// Go `ErrTrezorPINNeeded`: returned if opening the trezor requires a PIN code.
pub const ERR_TREZOR_PIN_NEEDED: &str = "trezor: pin needed";
/// Go `ErrTrezorPassphraseNeeded`: returned if opening the trezor requires a passphrase.
pub const ERR_TREZOR_PASSPHRASE_NEEDED: &str = "trezor: passphrase needed";
/// Go `errTrezorReplyInvalidHeader`.
pub(crate) const ERR_TREZOR_REPLY_INVALID_HEADER: &str = "trezor: invalid reply header";

#[derive(Default)]
struct State {
    device: Option<SharedDevice>,
    version: [u32; 3],
    label: String,
    pinwait: bool,
    passphrasewait: bool,
    failure: Option<Error>,
}

/// Go `trezorDriver`.
#[derive(Default)]
pub struct TrezorDriver {
    st: Mutex<State>,
}

/// A reply slot for [`TrezorDriver::trezor_exchange`] (Go's variadic `results ...proto.Message`).
pub(crate) trait Reply {
    fn kind(&self) -> u16;
    fn name(&self) -> &'static str {
        name(self.kind())
    }
    fn decode_from(&mut self, buf: &[u8]) -> Result<(), prost::DecodeError>;
}

impl<T: TrezorMessage> Reply for T {
    fn kind(&self) -> u16 {
        T::KIND
    }
    fn decode_from(&mut self, buf: &[u8]) -> Result<(), prost::DecodeError> {
        *self = T::decode(buf)?;
        Ok(())
    }
}

impl TrezorDriver {
    pub fn new() -> TrezorDriver {
        TrezorDriver::default()
    }

    fn device(&self) -> Option<SharedDevice> {
        self.st.lock().unwrap().device.clone()
    }

    fn fail(&self, e: &Error) {
        self.st.lock().unwrap().failure = Some(e.clone());
    }

    /// Go `trezorDerive`: sends a derivation request to the Trezor device and returns the
    /// Ethereum address located on that path.
    fn trezor_derive(&self, derivation_path: &[u32]) -> Result<Address, Error> {
        let mut address = EthereumAddress::default();
        self.trezor_exchange(&EthereumGetAddress { address_n: derivation_path.to_vec(), show_display: None }, &mut [&mut address])?;
        if let Some(addr) = address.address_bin.as_ref().filter(|a| !a.is_empty()) {
            // Older firmwares use binary formats
            return Ok(Address::from_slice(addr));
        }
        if let Some(addr) = address.address_hex.as_ref().filter(|a| !a.is_empty()) {
            // Newer firmwares use hexadecimal formats
            return Ok(Address::from_hex(addr));
        }
        Err(Error::other("missing derived address"))
    }

    /// Go `trezorSign`: sends the transaction to the Trezor wallet, and waits for the user to
    /// confirm or deny the transaction.
    fn trezor_sign(&self, derivation_path: &[u32], tx: &Transaction, chain_id: Option<&U256>) -> Result<(Address, Transaction), Error> {
        // Create the transaction initiation message
        let data = tx.data();
        let length = data.len() as u32;
        let trim = |v: U256| v.to_be_bytes_trimmed_vec();
        let mut request = EthereumSignTx {
            address_n: derivation_path.to_vec(),
            nonce: Some(trim(U256::from(tx.nonce()))),
            gas_price: Some(trim(tx.gas_price())),
            gas_limit: Some(trim(U256::from(tx.gas()))),
            value: Some(trim(tx.value())),
            data_length: Some(length),
            ..Default::default()
        };
        if let Some(to) = tx.to() {
            request.to_hex = Some(to.hex()); // Newer firmwares (old will ignore)
            request.to_bin = Some(to.0.to_vec()); // Older firmwares (new will ignore)
        }
        let mut rest: &[u8] = data;
        if length > 1024 {
            // Send the data chunked if that was requested
            request.data_initial_chunk = Some(rest[..1024].to_vec());
            rest = &rest[1024..];
        } else {
            request.data_initial_chunk = Some(rest.to_vec());
            rest = &[];
        }
        if let Some(c) = chain_id {
            // EIP-155 transaction, set chain ID explicitly (only 32 bit is supported!?)
            request.chain_id = Some(c.as_limbs()[0] as i64 as u32);
        }
        // Send the initiation message and stream content until a signature is returned
        let mut response = EthereumTxRequest::default();
        self.trezor_exchange(&request, &mut [&mut response])?;

        while let Some(dl) = response.data_length {
            if dl as usize > rest.len() {
                break;
            }
            let chunk = rest[..dl as usize].to_vec();
            rest = &rest[dl as usize..];
            self.trezor_exchange(&EthereumTxAck { data_chunk: Some(chunk) }, &mut [&mut response])?;
        }
        // Extract the Ethereum signature and do a sanity validation
        let r = response.signature_r.clone().unwrap_or_default();
        let s = response.signature_s.clone().unwrap_or_default();
        let v = response.signature_v.unwrap_or(0);
        if r.is_empty() || s.is_empty() || v == 0 {
            return Err(Error::other("reply lacks signature"));
        }
        let mut signature = r;
        signature.extend_from_slice(&s);
        signature.push(v as u8);

        // Create the correct signer and signature transform based on the chain ID
        let signer: Box<dyn Signer> = match chain_id {
            None => Box::new(HomesteadSigner),
            Some(c) => {
                signature[64] = signature[64].wrapping_sub(c.as_limbs()[0].wrapping_mul(2).wrapping_add(35) as u8);
                Box::new(EIP155Signer::new(Some(*c)))
            }
        };
        let signed = tx.with_signature(signer.as_ref(), &signature).map_err(|e| Error::other(e.to_string()))?;
        let sender = signer.sender(&signed).map_err(|e| Error::other(e.to_string()))?;
        Ok((sender, signed))
    }

    /// Go `trezorExchange`: performs a data exchange with the Trezor wallet, sending it a
    /// message and retrieving the response. If multiple responses are possible, the method
    /// will also return the index of the destination object used.
    pub(crate) fn trezor_exchange(&self, req: &dyn TrezorRequest, results: &mut [&mut dyn Reply]) -> Result<usize, Error> {
        let device = self.device().ok_or_else(|| Error::other("trezor: no device"))?;
        let mut dev = device.lock().unwrap();
        trezor_exchange_on(&mut **dev, req, results)
    }
}

/// A request message: its type id and encoded bytes.
pub(crate) trait TrezorRequest {
    fn type_id(&self) -> u16;
    fn encode_bytes(&self) -> Vec<u8>;
}

impl<T: TrezorMessage> TrezorRequest for T {
    fn type_id(&self) -> u16 {
        T::KIND
    }
    fn encode_bytes(&self) -> Vec<u8> {
        self.encode_to_vec()
    }
}

fn trezor_exchange_on(dev: &mut dyn super::UsbDevice, req: &dyn TrezorRequest, results: &mut [&mut dyn Reply]) -> Result<usize, Error> {
    // Construct the original message payload to chunk up
    let data = req.encode_bytes();
    let mut payload = vec![0u8; 8 + data.len()];
    payload[..2].copy_from_slice(&[0x23, 0x23]);
    payload[2..4].copy_from_slice(&req.type_id().to_be_bytes());
    payload[4..8].copy_from_slice(&(data.len() as u32).to_be_bytes());
    payload[8..].copy_from_slice(&data);

    // Stream all the chunks to the device
    let mut chunk = [0u8; 64];
    chunk[0] = 0x3f; // Report ID magic number

    let mut rest: &[u8] = &payload;
    while !rest.is_empty() {
        // Construct the new message to stream, padding with zeroes if needed
        if rest.len() > 63 {
            chunk[1..].copy_from_slice(&rest[..63]);
            rest = &rest[63..];
        } else {
            chunk[1..1 + rest.len()].copy_from_slice(rest);
            for b in &mut chunk[1 + rest.len()..] {
                *b = 0;
            }
            rest = &[];
        }
        // Send over to the device
        log::trace!("Data chunk sent to the Trezor chunk={}", hex::encode(chunk));
        dev.write(&chunk).map_err(|e| Error::other(io_error_text(&e)))?;
    }
    // Stream the reply back from the wallet in 64 byte chunks
    let mut kind: u16 = 0;
    let mut reply: Vec<u8> = vec![];
    let mut cap = 0usize;
    loop {
        // Read the next chunk from the Trezor wallet
        read_full(dev, &mut chunk).map_err(|e| Error::other(io_error_text(&e)))?;
        log::trace!("Data chunk received from the Trezor chunk={}", hex::encode(chunk));

        // Make sure the transport header matches (Go keys "first chunk" on `len(reply) == 0`)
        let first = reply.is_empty();
        if chunk[0] != 0x3f || (first && (chunk[1] != 0x23 || chunk[2] != 0x23)) {
            return Err(Error::other(ERR_TREZOR_REPLY_INVALID_HEADER));
        }
        // If it's the first chunk, retrieve the reply message type and total message length
        let body: &[u8];
        if first {
            kind = u16::from_be_bytes([chunk[3], chunk[4]]);
            cap = u32::from_be_bytes([chunk[5], chunk[6], chunk[7], chunk[8]]) as usize;
            reply = Vec::with_capacity(cap);
            body = &chunk[9..];
        } else {
            body = &chunk[1..];
        }
        // Append to the reply and stop when filled up
        let left = cap - reply.len();
        if left > body.len() {
            reply.extend_from_slice(body);
        } else {
            reply.extend_from_slice(&body[..left]);
            break;
        }
    }
    if kind == MESSAGE_TYPE_FAILURE {
        let failure = Failure::decode(reply.as_slice()).map_err(|e| Error::other(go_proto_error(&e)))?;
        return Err(Error::other(format!("trezor: {}", failure.message.unwrap_or_default())));
    }
    if kind == MESSAGE_TYPE_BUTTON_REQUEST {
        return trezor_exchange_on(dev, &ButtonAck {}, results);
    }
    for (i, res) in results.iter_mut().enumerate() {
        if res.kind() == kind {
            res.decode_from(&reply).map_err(|e| Error::other(go_proto_error(&e)))?;
            return Ok(i);
        }
    }
    let expected: Vec<&str> = results.iter().map(|r| r.name()).collect();
    Err(Error::other(format!("trezor: expected reply types [{}], got {}", expected.join(" "), name(kind))))
}

fn go_proto_error(e: &prost::DecodeError) -> String {
    format!("proto: {}", e)
}

impl Driver for TrezorDriver {
    /// Go `Status`.
    fn status(&self) -> (String, Option<Error>) {
        let st = self.st.lock().unwrap();
        if let Some(f) = &st.failure {
            return (format!("Failed: {}", f), Some(f.clone()));
        }
        if st.device.is_none() {
            return ("Closed".into(), None);
        }
        if st.pinwait {
            return (format!("Trezor v{}.{}.{} '{}' waiting for PIN", st.version[0], st.version[1], st.version[2], st.label), None);
        }
        (format!("Trezor v{}.{}.{} '{}' online", st.version[0], st.version[1], st.version[2], st.label), None)
    }

    /// Go `Open`: implements usbwallet.driver, attempting to initialize the connection to the
    /// Trezor hardware wallet. Initializing the Trezor is a two or three phase operation: an
    /// initial `Initialize` + `Ping` pair (PIN or passphrase requested), then the PIN
    /// (matrix-encoded) and/or passphrase passed back via `passphrase`.
    fn open(&self, device: SharedDevice, passphrase: &str) -> Result<(), Error> {
        let (pinwait, passphrasewait) = {
            let mut st = self.st.lock().unwrap();
            st.device = Some(device);
            st.failure = None;
            (st.pinwait, st.passphrasewait)
        };
        // If phase 1 is requested, init the connection and wait for user callback
        if passphrase.is_empty() && !passphrasewait {
            // If we're already waiting for a PIN entry, insta-return
            if pinwait {
                return Err(Error::other(ERR_TREZOR_PIN_NEEDED));
            }
            // Initialize a connection to the device
            let mut features = Features::default();
            self.trezor_exchange(&Initialize::default(), &mut [&mut features])?;
            {
                let mut st = self.st.lock().unwrap();
                st.version = [features.major_version.unwrap_or(0), features.minor_version.unwrap_or(0), features.patch_version.unwrap_or(0)];
                st.label = features.label.clone().unwrap_or_default();
            }
            // Do a manual ping, forcing the device to ask for its PIN and Passphrase
            let ask = true;
            let (mut pin_req, mut pass_req, mut success) = (PinMatrixRequest::default(), PassphraseRequest::default(), Success::default());
            let res = self.trezor_exchange(
                &Ping { pin_protection: Some(ask), passphrase_protection: Some(ask), ..Default::default() },
                &mut [&mut pin_req, &mut pass_req, &mut success],
            )?;
            // Only return the PIN request if the device wasn't unlocked until now
            match res {
                0 => {
                    self.st.lock().unwrap().pinwait = true;
                    return Err(Error::other(ERR_TREZOR_PIN_NEEDED));
                }
                1 => {
                    let mut st = self.st.lock().unwrap();
                    st.pinwait = false;
                    st.passphrasewait = true;
                    return Err(Error::other(ERR_TREZOR_PASSPHRASE_NEEDED));
                }
                2 => return Ok(()), // responded with trezor.Success
                _ => {}
            }
        }
        // Phase 2 requested with actual PIN entry
        if pinwait {
            self.st.lock().unwrap().pinwait = false;
            let (mut success, mut pass_req) = (Success::default(), PassphraseRequest::default());
            match self.trezor_exchange(&PinMatrixAck { pin: Some(passphrase.to_string()) }, &mut [&mut success, &mut pass_req]) {
                Err(e) => {
                    self.fail(&e);
                    return Err(e);
                }
                Ok(1) => {
                    self.st.lock().unwrap().passphrasewait = true;
                    return Err(Error::other(ERR_TREZOR_PASSPHRASE_NEEDED));
                }
                Ok(_) => {}
            }
        } else if passphrasewait {
            self.st.lock().unwrap().passphrasewait = false;
            let mut success = Success::default();
            if let Err(e) = self.trezor_exchange(&PassphraseAck { passphrase: Some(passphrase.to_string()), state: None }, &mut [&mut success]) {
                self.fail(&e);
                return Err(e);
            }
        }
        Ok(())
    }

    fn close(&self) -> Result<(), Error> {
        let mut st = self.st.lock().unwrap();
        st.version = [0; 3];
        st.label = String::new();
        st.pinwait = false;
        Ok(())
    }

    fn heartbeat(&self) -> Result<(), Error> {
        let mut success = Success::default();
        if let Err(e) = self.trezor_exchange(&Ping::default(), &mut [&mut success]) {
            self.fail(&e);
            return Err(e);
        }
        Ok(())
    }

    fn derive(&self, path: &DerivationPath) -> Result<Address, Error> {
        self.trezor_derive(path)
    }

    fn sign_tx(&self, path: &DerivationPath, tx: &Transaction, chain_id: Option<&U256>) -> Result<(Address, Transaction), Error> {
        if self.device().is_none() {
            return Err(Error::WalletClosed);
        }
        self.trezor_sign(path, tx, chain_id)
    }

    fn sign_typed_message(&self, _path: &DerivationPath, _domain_hash: &[u8], _message_hash: &[u8]) -> Result<Vec<u8>, Error> {
        Err(Error::NotSupported)
    }
}
