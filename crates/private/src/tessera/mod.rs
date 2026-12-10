//! Port of `private/engine/tessera`: the Tessera private transaction manager client.

pub mod version;

use crate::cache::{Cache, PrivateCacheItem};
use crate::engine::*;
use crate::http::{Client, Request, Response};
use crate::json::{decode_first, get_field, go_bytes, go_string, go_string_slice};
use crate::PrivateTransactionManager;
use quorum_common::{base64, base64_to_encrypted_payload_hash, base64_to_hash, empty_encrypted_payload_hash, DecryptRequest, EncryptedPayloadHash, EncryptedPayloadHashes, Hash};
use serde_json::Value;
use std::sync::RwLock;
use std::time::Duration;
pub use version::*;

/// What `os.Exit` does for fatal PTM failures (Go exits the process with status 112 when
/// Tessera cannot be reached for a transaction payload). Replaceable so tests can observe it.
pub static EXIT_HOOK: RwLock<fn(i32)> = RwLock::new(|code| std::process::exit(code));

/// Delay between retries of a failing `/transaction/` fetch (one second in Go).
pub static RETRY_DELAY: RwLock<Duration> = RwLock::new(Duration::from_secs(1));

pub struct TesseraPrivateTxManager {
    features: FeatureSet,
    client: Client,
    cache: Cache<PrivateCacheItem>,
}

/// Go `tessera.New`.
pub fn new(client: Client, version: &[u8]) -> TesseraPrivateTxManager {
    let ptm_version = match version::parse_version(version) {
        Ok(v) => v,
        Err(_) => {
            log::error!("Error parsing version components from the tessera version: {}. Unable to extract transaction manager features.", String::from_utf8_lossy(version));
            version::ZERO
        }
    };
    TesseraPrivateTxManager { features: FeatureSet::new(&version::tessera_version_features(ptm_version)), client, cache: Cache::new_default() }
}

fn ac_merkle_root_b64(extra: &ExtraMetadata) -> String {
    if !quorum_common::empty_hash(&extra.ac_merkle_root) {
        base64::encode_std(&extra.ac_merkle_root.0)
    } else {
        String::new()
    }
}

fn sorted_b64s(h: &EncryptedPayloadHashes) -> Vec<String> {
    let mut v = h.to_base64s();
    v.sort();
    v
}

// ---- request bodies (Go struct field order, json.Encoder output with trailing newline) ----

struct SendRequest<'a> {
    payload: &'a [u8],
    from: &'a str,
    to: &'a [String],
    affected: Vec<String>,
    exec_hash: String,
    privacy_flag: PrivacyFlagType,
    mandatory: Option<&'a [String]>,
}

impl SendRequest<'_> {
    fn json(&self, with_mandatory: bool) -> String {
        let mut s = format!("{{\"payload\":{}", go_bytes(self.payload));
        if !self.from.is_empty() {
            s += &format!(",\"from\":{}", go_string(self.from));
        }
        s += &format!(",\"to\":{},\"affectedContractTransactions\":{}", go_string_slice(self.to, true), go_string_slice(&self.affected, false));
        if !self.exec_hash.is_empty() {
            s += &format!(",\"execHash\":{}", go_string(&self.exec_hash));
        }
        s += &format!(",\"privacyFlag\":{}", self.privacy_flag.0);
        if with_mandatory {
            s += &format!(",\"mandatoryRecipients\":{}", go_string_slice(self.mandatory.unwrap_or(&[]), true));
        }
        s + "}\n"
    }
}

struct ReceiveResponse {
    payload: Option<Vec<u8>>,
    affected: Vec<String>,
    exec_hash: String,
    privacy_flag: PrivacyFlagType,
    managed_parties: Vec<String>,
    sender_key: String,
}

fn field_string(o: &serde_json::Map<String, Value>, n: &str, st: &str) -> Result<String, String> {
    match get_field(o, n) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(other) => Err(type_err(other, st, n, "string")),
    }
}

fn field_strings(o: &serde_json::Map<String, Value>, n: &str, st: &str) -> Result<Vec<String>, String> {
    match get_field(o, n) {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::Array(a)) => a.iter().map(|v| v.as_str().map(String::from).ok_or_else(|| type_err(v, st, n, "string"))).collect(),
        Some(other) => Err(type_err(other, st, n, "[]string")),
    }
}

/// A Go `[]byte` field: `None` when null/absent (nil slice).
fn field_bytes_opt(o: &serde_json::Map<String, Value>, n: &str, st: &str) -> Result<Option<Vec<u8>>, String> {
    match get_field(o, n) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => base64::decode_std(s.as_bytes()).map(Some).map_err(|e| e.to_string()),
        Some(other) => Err(type_err(other, st, n, "[]uint8")),
    }
}

fn field_bytes(o: &serde_json::Map<String, Value>, n: &str, st: &str) -> Result<Vec<u8>, String> {
    match get_field(o, n) {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::String(s)) => base64::decode_std(s.as_bytes()).map_err(|e| e.to_string()),
        Some(other) => Err(type_err(other, st, n, "[]uint8")),
    }
}

fn type_err(v: &Value, st: &str, field: &str, ty: &str) -> String {
    let kind = match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    format!("json: cannot unmarshal {} into Go struct field {}.{} of type {}", kind, st, field, ty)
}

fn parse_receive_response(v: &Value) -> Result<ReceiveResponse, String> {
    let o = match v {
        Value::Object(o) => o,
        Value::Null => return Ok(ReceiveResponse { payload: None, affected: vec![], exec_hash: String::new(), privacy_flag: PrivacyFlagType(0), managed_parties: vec![], sender_key: String::new() }),
        other => return Err(format!("json: cannot unmarshal {} into Go value of type tessera.receiveResponse", type_err(other, "", "", "").split(' ').nth(3).unwrap_or("value"))),
    };
    let flag = match get_field(o, "privacyFlag") {
        None | Some(Value::Null) => 0,
        Some(Value::Number(n)) => n.as_u64().ok_or_else(|| format!("json: cannot unmarshal number {} into Go struct field receiveResponse.privacyFlag of type engine.PrivacyFlagType", n))?,
        Some(other) => return Err(type_err(other, "receiveResponse", "privacyFlag", "engine.PrivacyFlagType")),
    };
    Ok(ReceiveResponse {
        payload: field_bytes_opt(o, "payload", "receiveResponse")?,
        affected: field_strings(o, "affectedContractTransactions", "receiveResponse")?,
        exec_hash: field_string(o, "execHash", "receiveResponse")?,
        privacy_flag: PrivacyFlagType(flag),
        managed_parties: field_strings(o, "managedParties", "receiveResponse")?,
        sender_key: field_string(o, "senderKey", "receiveResponse")?,
    })
}

struct SendResponse {
    key: String,
    managed_parties: Vec<String>,
    sender_key: String,
}

fn parse_send_response(v: &Value, st: &str) -> Result<SendResponse, String> {
    let o = match v {
        Value::Object(o) => o,
        Value::Null => return Ok(SendResponse { key: String::new(), managed_parties: vec![], sender_key: String::new() }),
        _ => return Err(format!("json: cannot unmarshal into Go value of type tessera.{}", st)),
    };
    Ok(SendResponse { key: field_string(o, "key", st)?, managed_parties: field_strings(o, "managedParties", st)?, sender_key: field_string(o, "senderKey", st)? })
}

impl TesseraPrivateTxManager {
    /// Go `submitJSON`. `body` is the already encoded request (Go's `json.Encoder` output) or
    /// `None` for no body. Returns the status code (-1 when no response was received) and the
    /// decoded response value.
    fn submit_json(&self, method: &str, path: &str, body: Option<String>) -> (i32, Result<Value, String>) {
        let mut api_version = "";
        if self.features.has_feature(MULTI_TENANCY) {
            api_version = "vnd.tessera-2.1+";
        }
        if self.features.has_feature(MANDATORY_RECIPIENTS) && (path == "/send" || path == "/sendsignedtx") {
            api_version = "vnd.tessera-4.0+";
        }
        if self.features.has_feature(MULTIPLE_PRIVATE_STATES) && path == "/groups/resident" {
            // for the groups API the Content-type/Accept is application/json
            api_version = "";
        }
        let req = new_optional_json_request(method, &self.client.full_path(path), body, api_version);
        let res = match self.client.do_request(&req) {
            Ok(r) => r,
            Err(e) => return (-1, Err(format!("unable to submit request (method:{},path:{}). Cause: {}", method, path, e))),
        };
        if res.status != 200 && res.status != 201 {
            return (res.status as i32, Err(format!("{} status: {}", res.status, String::from_utf8_lossy(&res.body))));
        }
        match decode_first(&res.body) {
            Ok(v) => (res.status as i32, Ok(v)),
            Err(e) => (res.status as i32, Err(format!("unable to decode response body for (method:{},path:{}). Cause: {}", method, path, e))),
        }
    }

    fn send_signed_payload_octet_stream(&self, signed_payload: &[u8], b64_to: &[String]) -> Result<(String, Vec<String>, Vec<u8>), String> {
        let req = Request {
            method: "POST".into(),
            url: self.client.full_path("/sendsignedtx"),
            headers: vec![("c11n-to".into(), b64_to.join(",")), ("Content-Type".into(), "application/octet-stream".into())],
            body: signed_payload.to_vec(),
        };
        let res = self.client.do_request(&req)?;
        if res.status != 200 {
            return Err(non_200(&res));
        }
        let sender = res.header_values("Tesserasender").first().cloned().unwrap_or_default();
        Ok((sender, res.header_values("Tesseramanagedparties"), res.body))
    }

    fn receive(&self, data: &EncryptedPayloadHash, is_raw: bool) -> Result<(String, Vec<String>, Option<Vec<u8>>, Option<ExtraMetadata>), PtmError> {
        if empty_encrypted_payload_hash(data) {
            return Ok((String::new(), vec![], None, None));
        }
        let mut cache_key = data.hex();
        if is_raw {
            // indicate the cache item is incomplete, this will be fulfilled in SendSignedTx
            cache_key = format!("{}-incomplete", cache_key);
        }
        if let Some(item) = self.cache.get(&cache_key) {
            return Ok((item.extra.sender.clone(), item.extra.managed_parties.clone(), item.payload.clone(), Some(item.extra)));
        }
        let uri = format!("/transaction/{}?isRaw={}", path_escape(&data.to_base64()), is_raw);
        let (mut status, mut result) = (0, Err(String::new()));
        for i in 0..5 {
            let (s, r) = self.submit_json("GET", &uri, None);
            status = s;
            result = r;
            if result.is_err() && status != 404 {
                log::warn!("Failed to fetch data from tessera retry={} uri={} statuscode={} err={:?}", i, uri, status, result.as_ref().err());
                std::thread::sleep(*RETRY_DELAY.read().unwrap());
                continue;
            }
            break;
        }
        if status == 404 {
            log::debug!("data not found in tessera uri={} statuscode={}", uri, status);
            return Ok((String::new(), vec![], None, None));
        } else if let Err(e) = &result {
            log::error!("Failed to fetch data from tessera uri={} statuscode={} err={}", uri, status, e);
            (EXIT_HOOK.read().unwrap())(112);
            return Err(PtmError::new(e.clone()));
        }
        let response = parse_receive_response(&result.unwrap()).map_err(PtmError)?;
        let extra = if !is_raw {
            let ac_hashes = EncryptedPayloadHashes::from_base64s(&response.affected).map_err(|e| PtmError::new(format!("unable to decode ACOTHs {}. Cause: {}", go_fmt_strings(&response.affected), e)))?;
            let ac_merkle_root = base64_to_hash(&response.exec_hash).map_err(|e| PtmError::new(format!("unable to decode execution hash {}. Cause: {}", response.exec_hash, e)))?;
            ExtraMetadata { ac_hashes, ac_merkle_root, privacy_flag: response.privacy_flag, managed_parties: response.managed_parties.clone(), sender: response.sender_key.clone(), mandatory_recipients: vec![] }
        } else {
            ExtraMetadata { managed_parties: response.managed_parties.clone(), sender: response.sender_key.clone(), ..Default::default() }
        };
        self.cache.set(&cache_key, PrivateCacheItem { payload: response.payload.clone(), extra: extra.clone() });
        Ok((response.sender_key, response.managed_parties, response.payload.clone(), Some(extra)))
    }

    fn get_text(&self, request_url: &str, what: &str, non_200_prefix: &str) -> Result<String, PtmError> {
        let req = Request { method: "GET".into(), url: self.client.full_path(request_url), ..Default::default() };
        let res = match self.client.do_request(&req) {
            Ok(r) => r,
            Err(e) => {
                log::error!("Failed to get {} from tessera err={}", what, e);
                return Err(PtmError(e));
            }
        };
        if res.status != 200 {
            return Err(PtmError(non_200(&res).replacen("Non-200", non_200_prefix, 1)));
        }
        Ok(String::from_utf8_lossy(&res.body).into_owned())
    }
}

/// `fmt.Errorf("Non-200 status code: %+v", res)`.
fn non_200(res: &Response) -> String {
    format!("Non-200 status code: {}", res.go_plus_v())
}

/// `fmt` of a `[]string` with `%v`.
fn go_fmt_strings(s: &[String]) -> String {
    format!("[{}]", s.join(" "))
}

/// Go `url.PathEscape`.
pub fn path_escape(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'$' | b'&' | b'+' | b'=' | b':' | b'@');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn new_optional_json_request(method: &str, url: &str, body: Option<String>, api_version: &str) -> Request {
    Request {
        method: method.into(),
        url: url.into(),
        headers: vec![
            ("User-Agent".into(), format!("quorum-v{}", quorum_params::QUORUM_VERSION)),
            ("Content-type".into(), format!("application/{}json", api_version)),
            ("Accept".into(), format!("application/{}json", api_version)),
        ],
        body: body.unwrap_or_default().into_bytes(),
    }
}

impl PrivateTransactionManager for TesseraPrivateTxManager {
    fn send(&self, data: &[u8], from: &str, to: &[String], extra: &ExtraMetadata) -> Result<(String, Vec<String>, EncryptedPayloadHash), PtmError> {
        if extra.privacy_flag.is_not_standard_private() && !self.features.has_feature(PRIVACY_ENHANCEMENTS) {
            return Err(err_private_tx_manager_does_not_support_privacy_enhancements());
        }
        if extra.privacy_flag == PRIVACY_FLAG_MANDATORY_RECIPIENTS && !self.features.has_feature(MANDATORY_RECIPIENTS) {
            return Err(err_private_tx_manager_does_not_support_mandatory_recipients());
        }
        let body = SendRequest {
            payload: data,
            from,
            to,
            affected: sorted_b64s(&extra.ac_hashes),
            exec_hash: ac_merkle_root_b64(extra),
            privacy_flag: extra.privacy_flag,
            mandatory: Some(&extra.mandatory_recipients),
        }
        .json(true);
        let (_, r) = self.submit_json("POST", "/send", Some(body));
        let response = parse_send_response(&r.map_err(PtmError)?, "sendResponse").map_err(PtmError)?;
        let eph = base64_to_encrypted_payload_hash(&response.key).map_err(|e| PtmError::new(format!("unable to decode encrypted payload hash: {}. Cause: {}", response.key, e)))?;
        self.cache.set(
            &eph.hex(),
            PrivateCacheItem {
                payload: Some(data.to_vec()),
                extra: ExtraMetadata {
                    ac_hashes: extra.ac_hashes.clone(),
                    ac_merkle_root: extra.ac_merkle_root,
                    privacy_flag: extra.privacy_flag,
                    managed_parties: response.managed_parties.clone(),
                    sender: response.sender_key.clone(),
                    mandatory_recipients: vec![],
                },
            },
        );
        Ok((response.sender_key, response.managed_parties, eph))
    }

    fn encrypt_payload(&self, data: &[u8], from: &str, to: &[String], extra: &ExtraMetadata) -> Result<Vec<u8>, PtmError> {
        let body = SendRequest { payload: data, from, to, affected: sorted_b64s(&extra.ac_hashes), exec_hash: ac_merkle_root_b64(extra), privacy_flag: extra.privacy_flag, mandatory: None }.json(true);
        let (_, r) = self.submit_json("POST", "/encodedpayload/create", Some(body));
        let v = r.map_err(PtmError)?;
        // encryptPayloadResponse re-marshalled
        let o = match &v {
            Value::Object(o) => o.clone(),
            _ => serde_json::Map::new(),
        };
        // Go keeps nil (null/absent) and empty (`""`, `[]`) slices apart when it marshals the response again
        let bytes = |n: &str| -> Result<String, PtmError> { Ok(field_bytes_opt(&o, n, "encryptPayloadResponse").map_err(PtmError)?.map_or("null".to_string(), |b| go_bytes(&b))) };
        let strs = |n: &str| -> Result<String, PtmError> {
            Ok(match get_field(&o, n) {
                None | Some(Value::Null) => "null".to_string(),
                _ => go_string_slice(&field_strings(&o, n, "encryptPayloadResponse").map_err(PtmError)?, false),
            })
        };
        let out = format!(
            "{{\"senderKey\":{},\"cipherText\":{},\"cipherTextNonce\":{},\"recipientBoxes\":{},\"recipientNonce\":{},\"recipientKeys\":{}}}",
            bytes("senderKey")?,
            bytes("cipherText")?,
            bytes("cipherTextNonce")?,
            strs("recipientBoxes")?,
            bytes("recipientNonce")?,
            strs("recipientKeys")?,
        );
        Ok(out.into_bytes())
    }

    fn store_raw(&self, data: &[u8], from: &str) -> Result<EncryptedPayloadHash, PtmError> {
        let mut body = format!("{{\"payload\":{}", go_bytes(data));
        if !from.is_empty() {
            body += &format!(",\"from\":{}", go_string(from));
        }
        body += "}\n";
        let (_, r) = self.submit_json("POST", "/storeraw", Some(body));
        let response = parse_send_response(&r.map_err(PtmError)?, "sendResponse").map_err(PtmError)?;
        let eph = base64_to_encrypted_payload_hash(&response.key).map_err(|e| PtmError::new(format!("unable to decode encrypted payload hash: {}. Cause: {}", response.key, e)))?;
        let extra = ExtraMetadata { managed_parties: vec![from.to_string()], sender: from.to_string(), ..Default::default() };
        self.cache.set(&format!("{}-incomplete", eph.hex()), PrivateCacheItem { payload: Some(data.to_vec()), extra });
        Ok(eph)
    }

    fn send_signed_tx(&self, data: &EncryptedPayloadHash, to: &[String], extra: &ExtraMetadata) -> Result<(String, Vec<String>, Vec<u8>), PtmError> {
        if extra.privacy_flag.is_not_standard_private() && !self.features.has_feature(PRIVACY_ENHANCEMENTS) {
            return Err(err_private_tx_manager_does_not_support_privacy_enhancements());
        }
        if extra.privacy_flag == PRIVACY_FLAG_MANDATORY_RECIPIENTS && !self.features.has_feature(MANDATORY_RECIPIENTS) {
            return Err(err_private_tx_manager_does_not_support_mandatory_recipients());
        }
        let (key, managed_parties, sender_key);
        // The /sendsignedtx has been updated as part of privacy enhancements to support a json
        // payload. If an older tessera is used - invoke the octetstream version.
        if self.features.has_feature(PRIVACY_ENHANCEMENTS) {
            let mut body = format!("{{\"hash\":{},\"to\":{},\"affectedContractTransactions\":{}", go_bytes(data.bytes()), go_string_slice(to, true), go_string_slice(&sorted_b64s(&extra.ac_hashes), false));
            let exec = ac_merkle_root_b64(extra);
            if !exec.is_empty() {
                body += &format!(",\"execHash\":{}", go_string(&exec));
            }
            body += &format!(",\"privacyFlag\":{},\"mandatoryRecipients\":{}}}\n", extra.privacy_flag.0, go_string_slice(&extra.mandatory_recipients, true));
            let (_, r) = self.submit_json("POST", "/sendsignedtx", Some(body));
            let response = parse_send_response(&r.map_err(PtmError)?, "sendSignedTxResponse").map_err(PtmError)?;
            key = response.key;
            managed_parties = response.managed_parties;
            sender_key = response.sender_key;
        } else {
            let (sender, parties, returned_hash) = self.send_signed_payload_octet_stream(data.bytes(), to).map_err(PtmError)?;
            key = String::from_utf8_lossy(&returned_hash).into_owned();
            managed_parties = parties;
            sender_key = sender;
        }
        let hash_bytes = base64::decode_std(key.as_bytes()).map_err(|e| PtmError::new(e.to_string()))?;
        // pull incomplete cache item and inject new cache item with complete information
        let cache_key = data.hex();
        let cache_key_temp = format!("{}-incomplete", cache_key);
        if let Some(incomplete) = self.cache.get(&cache_key_temp) {
            self.cache.set(
                &cache_key,
                PrivateCacheItem {
                    payload: incomplete.payload,
                    extra: ExtraMetadata { ac_hashes: extra.ac_hashes.clone(), ac_merkle_root: extra.ac_merkle_root, privacy_flag: extra.privacy_flag, managed_parties: managed_parties.clone(), sender: sender_key.clone(), mandatory_recipients: vec![] },
                },
            );
            self.cache.delete(&cache_key_temp);
        }
        Ok((sender_key, managed_parties, hash_bytes))
    }

    fn receive(&self, hash: &EncryptedPayloadHash) -> Result<(String, Vec<String>, Option<Vec<u8>>, Option<ExtraMetadata>), PtmError> {
        TesseraPrivateTxManager::receive(self, hash, false)
    }

    fn receive_raw(&self, hash: &EncryptedPayloadHash) -> Result<(Option<Vec<u8>>, String, Option<ExtraMetadata>), PtmError> {
        let (sender, _, data, extra) = TesseraPrivateTxManager::receive(self, hash, true)?;
        Ok((data, sender, extra))
    }

    fn is_sender(&self, tx_hash: &EncryptedPayloadHash) -> Result<bool, PtmError> {
        let out = self.get_text(&format!("/transaction/{}/isSender", path_escape(&tx_hash.to_base64())), "isSender", "non-200")?;
        // strconv.ParseBool
        match out.as_str() {
            "1" | "t" | "T" | "TRUE" | "true" | "True" => Ok(true),
            "0" | "f" | "F" | "FALSE" | "false" | "False" => Ok(false),
            _ => Err(PtmError::new(format!("strconv.ParseBool: parsing {:?}: invalid syntax", out))),
        }
    }

    fn get_participants(&self, tx_hash: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        let out = self.get_text(&format!("/transaction/{}/participants", path_escape(&tx_hash.to_base64())), "participants", "Non-200")?;
        Ok(out.split(',').map(String::from).collect())
    }

    fn get_mandatory(&self, tx_hash: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        let out = self.get_text(&format!("/transaction/{}/mandatory", path_escape(&tx_hash.to_base64())), "mandatory recipients", "Non-200")?;
        Ok(out.split(',').map(String::from).collect())
    }

    fn decrypt_payload(&self, payload: &DecryptRequest) -> Result<(Vec<u8>, ExtraMetadata), PtmError> {
        let body = crate::json::decrypt_request_json(payload) + "\n";
        let (_, r) = self.submit_json("POST", "/encodedpayload/decrypt", Some(body));
        let response = parse_receive_response(&r.map_err(PtmError)?).map_err(PtmError)?;
        let ac_hashes = EncryptedPayloadHashes::from_base64s(&response.affected).map_err(|e| PtmError::new(format!("unable to decode ACOTHs {}. Cause: {}", go_fmt_strings(&response.affected), e)))?;
        let ac_merkle_root: Hash = base64_to_hash(&response.exec_hash).map_err(|e| PtmError::new(format!("unable to decode execution hash {}. Cause: {}", response.exec_hash, e)))?;
        Ok((response.payload.unwrap_or_default(), ExtraMetadata { ac_hashes, ac_merkle_root, privacy_flag: response.privacy_flag, ..Default::default() }))
    }

    fn groups(&self) -> Result<Vec<PrivacyGroup>, PtmError> {
        let (_, r) = self.submit_json("GET", "/groups/resident", None);
        match r.map_err(PtmError)? {
            Value::Array(a) => Ok(a.iter().filter_map(PrivacyGroup::from_json_value).collect()),
            _ => Ok(vec![]),
        }
    }

    fn name(&self) -> String {
        "Tessera".into()
    }

    fn has_feature(&self, f: Feature) -> bool {
        self.features.has_feature(f)
    }

    fn is_tessera(&self) -> bool {
        true
    }
}
