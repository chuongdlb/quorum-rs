//! Port of `accounts/usbwallet/ledger.go`: the Ledger Nano S/X Ethereum app driver.

use super::wallet::Driver;
use super::{io_error_text, read_full, SharedDevice};
use crate::error::Error;
use crate::hd::{DerivationPath, DEFAULT_BASE_DERIVATION_PATH};
use quorum_common::{Address, U256};
use quorum_rlp::Value;
use quorum_types::{EIP155Signer, HomesteadSigner, Signer, Transaction};
use std::sync::Mutex;

const LEDGER_OP_RETRIEVE_ADDRESS: u8 = 0x02;
const LEDGER_OP_SIGN_TRANSACTION: u8 = 0x04;
const LEDGER_OP_GET_CONFIGURATION: u8 = 0x06;
const LEDGER_OP_SIGN_TYPED_MESSAGE: u8 = 0x0c;

const LEDGER_P1_DIRECTLY_FETCH_ADDRESS: u8 = 0x00;
const LEDGER_P1_INIT_TYPED_MESSAGE_DATA: u8 = 0x00;
const LEDGER_P1_INIT_TRANSACTION_DATA: u8 = 0x00;
const LEDGER_P1_CONT_TRANSACTION_DATA: u8 = 0x80;
const LEDGER_P2_DISCARD_ADDRESS_CHAIN_CODE: u8 = 0x00;

/// Go `errLedgerReplyInvalidHeader`.
pub(crate) const ERR_LEDGER_REPLY_INVALID_HEADER: &str = "ledger: invalid reply header";
/// Go `errLedgerInvalidVersionReply`.
pub(crate) const ERR_LEDGER_INVALID_VERSION_REPLY: &str = "ledger: invalid version reply";

#[derive(Default)]
struct State {
    device: Option<SharedDevice>,
    /// Current version of the Ledger firmware (zero if app is offline)
    version: [u8; 3],
    /// Whether the Ledger is in browser mode (reply channel mismatch)
    browser: bool,
    /// Any failure that would make the device unusable
    failure: Option<Error>,
}

/// Go `ledgerDriver`.
#[derive(Default)]
pub struct LedgerDriver {
    st: Mutex<State>,
}

impl LedgerDriver {
    pub fn new() -> LedgerDriver {
        LedgerDriver::default()
    }

    fn offline(&self) -> bool {
        self.st.lock().unwrap().version == [0, 0, 0]
    }

    fn device(&self) -> Result<SharedDevice, Error> {
        self.st.lock().unwrap().device.clone().ok_or(Error::WalletClosed)
    }

    /// Go `ledgerVersion`: retrieves the current version of the Ethereum wallet app running
    /// on the Ledger wallet.
    fn ledger_version(&self) -> Result<[u8; 3], Error> {
        // Send the request and wait for the response
        let reply = self.ledger_exchange(LEDGER_OP_GET_CONFIGURATION, 0, 0, &[])?;
        if reply.len() != 4 {
            return Err(Error::other(ERR_LEDGER_INVALID_VERSION_REPLY));
        }
        // Cache the version for future reference
        let mut version = [0u8; 3];
        version.copy_from_slice(&reply[1..]);
        Ok(version)
    }

    /// Go `ledgerDerive`: retrieves the currently active Ethereum address from a Ledger wallet
    /// at the specified derivation path.
    fn ledger_derive(&self, derivation_path: &[u32]) -> Result<Address, Error> {
        // Flatten the derivation path into the Ledger request
        let path = flatten_path(derivation_path);
        // Send the request and wait for the response
        let mut reply = self.ledger_exchange(LEDGER_OP_RETRIEVE_ADDRESS, LEDGER_P1_DIRECTLY_FETCH_ADDRESS, LEDGER_P2_DISCARD_ADDRESS_CHAIN_CODE, &path)?;
        // Discard the public key, we don't need that for now
        if reply.is_empty() || reply.len() < 1 + reply[0] as usize {
            return Err(Error::other("reply lacks public key entry"));
        }
        reply = reply[1 + reply[0] as usize..].to_vec();

        // Extract the Ethereum hex address string
        if reply.is_empty() || reply.len() < 1 + reply[0] as usize {
            return Err(Error::other("reply lacks address entry"));
        }
        let hexstr = &reply[1..1 + reply[0] as usize];

        // Decode the hex sting into an Ethereum address and return
        let mut address = [0u8; 20];
        decode_hex_into(hexstr, &mut address)?;
        Ok(Address(address))
    }

    /// Go `ledgerSign`: sends the transaction to the Ledger wallet, and waits for the user to
    /// confirm or deny the transaction.
    fn ledger_sign(&self, derivation_path: &[u32], tx: &Transaction, chain_id: Option<&U256>) -> Result<(Address, Transaction), Error> {
        // Flatten the derivation path into the Ledger request
        let mut path = flatten_path(derivation_path);
        // Create the transaction RLP based on whether legacy or EIP155 signing was requested
        let big = |v: &U256| Value::Bytes(v.to_be_bytes_trimmed_vec());
        let mut items = vec![
            Value::Bytes(U256::from(tx.nonce()).to_be_bytes_trimmed_vec()),
            big(&tx.gas_price()),
            Value::Bytes(U256::from(tx.gas()).to_be_bytes_trimmed_vec()),
            // a nil `*common.Address` encodes as the empty string
            Value::Bytes(tx.to().map(|a| a.0.to_vec()).unwrap_or_default()),
            big(&tx.value()),
            Value::Bytes(tx.data().to_vec()),
        ];
        if let Some(c) = chain_id {
            items.push(big(c));
            items.push(Value::Bytes(vec![]));
            items.push(Value::Bytes(vec![]));
        }
        let txrlp = quorum_rlp::encode(&Value::List(items));
        path.extend(txrlp);
        let mut payload = path;

        // Send the transaction to the wallet and wait for the response
        let mut op = LEDGER_P1_INIT_TRANSACTION_DATA;
        let mut reply = vec![];
        while !payload.is_empty() {
            // Calculate the size of the next data chunk
            let chunk = payload.len().min(255);
            reply = self.ledger_exchange(LEDGER_OP_SIGN_TRANSACTION, op, 0, &payload[..chunk])?;
            // Shift the payload and ensure subsequent chunks are marked as such
            payload = payload[chunk..].to_vec();
            op = LEDGER_P1_CONT_TRANSACTION_DATA;
        }
        // Extract the Ethereum signature and do a sanity validation
        if reply.len() != 65 {
            return Err(Error::other("reply lacks signature"));
        }
        let mut signature: Vec<u8> = reply[1..].to_vec();
        signature.push(reply[0]);

        // Create the correct signer and signature transform based on the chain ID
        let signer: Box<dyn Signer> = match chain_id {
            None => Box::new(HomesteadSigner),
            Some(c) => {
                signature[64] = signature[64].wrapping_sub((c.as_limbs()[0].wrapping_mul(2).wrapping_add(35)) as u8);
                Box::new(EIP155Signer::new(Some(*c)))
            }
        };
        let signed = tx.with_signature(signer.as_ref(), &signature).map_err(|e| Error::other(e.to_string()))?;
        let sender = signer.sender(&signed).map_err(|e| Error::other(e.to_string()))?;
        Ok((sender, signed))
    }

    /// Go `ledgerSignTypedMessage`: sends the transaction to the Ledger wallet, and waits for
    /// the user to confirm or deny the transaction.
    fn ledger_sign_typed_message(&self, derivation_path: &[u32], domain_hash: &[u8], message_hash: &[u8]) -> Result<Vec<u8>, Error> {
        // Flatten the derivation path into the Ledger request
        let mut payload = flatten_path(derivation_path);
        payload.extend_from_slice(domain_hash);
        payload.extend_from_slice(message_hash);

        // Send the request and wait for the response
        let reply = self.ledger_exchange(LEDGER_OP_SIGN_TYPED_MESSAGE, LEDGER_P1_INIT_TYPED_MESSAGE_DATA, 0, &payload)?;
        // Extract the Ethereum signature and do a sanity validation
        if reply.len() != 65 {
            return Err(Error::other("reply lacks signature"));
        }
        let mut signature: Vec<u8> = reply[1..].to_vec();
        signature.push(reply[0]);
        Ok(signature)
    }

    /// Go `ledgerExchange`: performs a data exchange with the Ledger wallet, sending it a
    /// message and retrieving the response.
    ///
    /// The common transport header is defined as follows:
    /// ```text
    /// Description                                      | Length
    /// -------------------------------------------------+--------
    /// Communication channel ID (big endian)            | 2 bytes
    /// Command tag                                      | 1 byte
    /// Packet sequence index (big endian)               | 2 bytes
    /// Payload                                          | arbitrary
    /// ```
    /// The Communication channel ID allows commands multiplexing over the same physical link.
    /// It is not used for the time being, and should be set to 0101 to avoid compatibility
    /// issues with implementations ignoring a leading 00 byte.
    ///
    /// The Command tag describes the message content. Use TAG_APDU (0x05) for standard APDU
    /// payloads, or TAG_PING (0x02) for a simple link test.
    ///
    /// The Packet sequence index describes the current sequence for fragmented payloads. The
    /// first fragment index is 0.
    ///
    /// APDU Command payloads are encoded as follows:
    /// ```text
    /// Description              | Length
    /// -----------------------------------
    /// APDU length (big endian) | 2 bytes
    /// APDU CLA                 | 1 byte
    /// APDU INS                 | 1 byte
    /// APDU P1                  | 1 byte
    /// APDU P2                  | 1 byte
    /// APDU length              | 1 byte
    /// Optional APDU data       | arbitrary
    /// ```
    pub(crate) fn ledger_exchange(&self, opcode: u8, p1: u8, p2: u8, data: &[u8]) -> Result<Vec<u8>, Error> {
        let device = self.device()?;
        let mut dev = device.lock().unwrap();
        // Construct the message payload, possibly split into multiple chunks
        let mut apdu = Vec::with_capacity(7 + data.len());
        apdu.extend_from_slice(&((5 + data.len()) as u16).to_be_bytes());
        apdu.extend_from_slice(&[0xe0, opcode, p1, p2, data.len() as u8]);
        apdu.extend_from_slice(data);

        // Stream all the chunks to the device
        let header = [0x01u8, 0x01, 0x05, 0x00, 0x00]; // Channel ID and command tag appended
        let space = 64 - header.len();
        let mut i = 0u16;
        let mut rest: &[u8] = &apdu;
        while !rest.is_empty() {
            // Construct the new message to stream
            let mut chunk = header.to_vec();
            chunk[3..5].copy_from_slice(&i.to_be_bytes());
            if rest.len() > space {
                chunk.extend_from_slice(&rest[..space]);
                rest = &rest[space..];
            } else {
                chunk.extend_from_slice(rest);
                rest = &[];
            }
            // Send over to the device
            log::trace!("Data chunk sent to the Ledger chunk={}", hex::encode(&chunk));
            // Go sends the (unpadded) final chunk as is
            dev.write(&chunk).map_err(|e| Error::other(io_error_text(&e)))?;
            i += 1;
        }
        // Stream the reply back from the wallet in 64 byte chunks
        let mut reply: Vec<u8> = vec![];
        let mut want = 0usize;
        let mut chunk = [0u8; 64];
        loop {
            // Read the next chunk from the Ledger wallet
            read_full(&mut **dev, &mut chunk).map_err(|e| Error::other(io_error_text(&e)))?;
            log::trace!("Data chunk received from the Ledger chunk={}", hex::encode(chunk));

            // Make sure the transport header matches
            if chunk[0] != 0x01 || chunk[1] != 0x01 || chunk[2] != 0x05 {
                return Err(Error::other(ERR_LEDGER_REPLY_INVALID_HEADER));
            }
            // If it's the first chunk, retrieve the total message length
            let payload: &[u8];
            if chunk[3] == 0x00 && chunk[4] == 0x00 {
                want = u16::from_be_bytes([chunk[5], chunk[6]]) as usize;
                reply = Vec::with_capacity(want);
                payload = &chunk[7..];
            } else {
                payload = &chunk[5..];
            }
            // Append to the reply and stop when filled up
            let left = want - reply.len();
            if left > payload.len() {
                reply.extend_from_slice(payload);
            } else {
                reply.extend_from_slice(&payload[..left]);
                break;
            }
        }
        // the two trailing status bytes (0x9000) are dropped
        let n = reply.len().saturating_sub(2);
        reply.truncate(n);
        Ok(reply)
    }
}

fn flatten_path(derivation_path: &[u32]) -> Vec<u8> {
    let mut path = vec![0u8; 1 + 4 * derivation_path.len()];
    path[0] = derivation_path.len() as u8;
    for (i, component) in derivation_path.iter().enumerate() {
        path[1 + 4 * i..5 + 4 * i].copy_from_slice(&component.to_be_bytes());
    }
    path
}

/// Go `hex.Decode` into a fixed buffer (errors carry Go's texts).
fn decode_hex_into(src: &[u8], dst: &mut [u8]) -> Result<(), Error> {
    let mut n = 0;
    let mut i = 0;
    let val = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    while i + 1 < src.len() {
        let a = val(src[i]).ok_or_else(|| Error::other(format!("encoding/hex: invalid byte: {}", go_rune_text(src[i]))))?;
        let b = val(src[i + 1]).ok_or_else(|| Error::other(format!("encoding/hex: invalid byte: {}", go_rune_text(src[i + 1]))))?;
        // Go would panic on a destination overflow
        let slot = dst.get_mut(n).ok_or_else(|| Error::other("address entry too long"))?;
        *slot = (a << 4) | b;
        n += 1;
        i += 2;
    }
    if src.len() % 2 == 1 {
        // Go checks the last character first for validity, then reports odd length
        if val(src[src.len() - 1]).is_none() {
            return Err(Error::other(format!("encoding/hex: invalid byte: {}", go_rune_text(src[src.len() - 1]))));
        }
        return Err(Error::other("encoding/hex: odd length hex string"));
    }
    Ok(())
}

/// Go `InvalidByteError` text: `U+0067 'g'`.
fn go_rune_text(b: u8) -> String {
    format!("U+{:04X} {:?}", b as u32, b as char).replace('"', "'")
}

impl Driver for LedgerDriver {
    /// Go `Status`: returns a textual status to aid the user in the current state of the wallet.
    fn status(&self) -> (String, Option<Error>) {
        let st = self.st.lock().unwrap();
        if let Some(f) = &st.failure {
            return (format!("Failed: {}", f), Some(f.clone()));
        }
        if st.browser {
            return ("Ethereum app in browser mode".into(), None);
        }
        if st.version == [0, 0, 0] {
            return ("Ethereum app offline".into(), None);
        }
        (format!("Ethereum app v{}.{}.{} online", st.version[0], st.version[1], st.version[2]), None)
    }

    /// Go `Open`: implements usbwallet.driver, attempting to initialize the connection to the
    /// Ledger hardware wallet. The Ledger does not require a user passphrase, so that
    /// parameter is silently discarded.
    fn open(&self, device: SharedDevice, _passphrase: &str) -> Result<(), Error> {
        {
            let mut st = self.st.lock().unwrap();
            st.device = Some(device);
            st.failure = None;
        }
        // Try to resolve the Ethereum app's version, will fail prior to v1.0.2
        if let Err(e) = self.ledger_derive(&DEFAULT_BASE_DERIVATION_PATH) {
            // Ethereum app is not running or in browser mode, nothing more to do, return
            if e == Error::other(ERR_LEDGER_REPLY_INVALID_HEADER) {
                self.st.lock().unwrap().browser = true;
            }
            return Ok(());
        }
        // Try to resolve the Ethereum app's version, will fail prior to v1.0.2
        let version = self.ledger_version().unwrap_or([1, 0, 0]); // Assume worst case, can't verify if v1.0.0 or v1.0.1
        self.st.lock().unwrap().version = version;
        Ok(())
    }

    /// Go `Close`: implements usbwallet.driver, cleaning up and metadata maintained within the
    /// Ledger driver.
    fn close(&self) -> Result<(), Error> {
        let mut st = self.st.lock().unwrap();
        st.browser = false;
        st.version = [0; 3];
        Ok(())
    }

    /// Go `Heartbeat`: implements usbwallet.driver, performing a sanity check against the
    /// Ledger to see if it's still online.
    fn heartbeat(&self) -> Result<(), Error> {
        match self.ledger_version() {
            Err(e) if e != Error::other(ERR_LEDGER_INVALID_VERSION_REPLY) => {
                self.st.lock().unwrap().failure = Some(e.clone());
                Err(e)
            }
            _ => Ok(()),
        }
    }

    fn derive(&self, path: &DerivationPath) -> Result<Address, Error> {
        self.ledger_derive(path)
    }

    fn sign_tx(&self, path: &DerivationPath, tx: &Transaction, chain_id: Option<&U256>) -> Result<(Address, Transaction), Error> {
        // If the Ethereum app doesn't run, abort
        if self.offline() {
            return Err(Error::WalletClosed);
        }
        // Ensure the wallet is capable of signing the given transaction
        let version = self.st.lock().unwrap().version;
        if chain_id.is_some() && version[0] <= 1 && version[1] <= 0 && version[2] <= 2 {
            return Err(Error::other(format!(
                "Ledger v{}.{}.{} doesn't support signing this transaction, please update to v1.0.3 at least",
                version[0], version[1], version[2]
            )));
        }
        self.ledger_sign(path, tx, chain_id)
    }

    fn sign_typed_message(&self, path: &DerivationPath, domain_hash: &[u8], message_hash: &[u8]) -> Result<Vec<u8>, Error> {
        // If the Ethereum app doesn't run, abort
        if self.offline() {
            return Err(Error::WalletClosed);
        }
        // Ensure the wallet is capable of signing the given transaction
        let version = self.st.lock().unwrap().version;
        if version[0] < 1 && version[1] < 5 {
            return Err(Error::other(format!(
                "Ledger version >= 1.5.0 required for EIP-712 signing (found version v{}.{}.{})",
                version[0], version[1], version[2]
            )));
        }
        self.ledger_sign_typed_message(path, domain_hash, message_hash)
    }
}
