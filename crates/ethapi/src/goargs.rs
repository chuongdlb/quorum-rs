//! Decoding of struct-valued RPC arguments with the behaviour and error texts of Go's
//! `encoding/json` (case-insensitive keys, unknown keys ignored, later duplicates win, errors
//! naming `Go struct field <Struct>.<field> of type <T>`).

use quorum_rpc::json::{kind_name, object_members, skip_ws, unquote};
use quorum_rpc::RpcArg;

/// The members of a JSON object being decoded into the Go struct `ty`.
pub struct StructArgs<'a> {
    ty: String,
    members: Vec<(String, &'a [u8])>,
    /// the first saved (non-fatal) error
    saved: Option<String>,
}

/// Go's `json.Unmarshal` of `raw` into a struct called `go_type` (`ethapi.CallArgs`, ...):
/// `null` is a no-op, an object is decoded, anything else is a type error.
pub fn open<'a>(raw: &'a [u8], go_type: &str) -> Result<Option<StructArgs<'a>>, String> {
    let i = skip_ws(raw, 0);
    match raw.get(i) {
        Some(b'n') | None => Ok(None),
        Some(b'{') => {
            let name = go_type.rsplit('.').next().unwrap_or(go_type).to_string();
            Ok(Some(StructArgs { ty: name, members: object_members(raw).into_iter().map(|(k, v)| (unquote(k), v)).collect(), saved: None }))
        }
        Some(c) => Err(format!("json: cannot unmarshal {} into Go value of type {}", kind_name(*c), go_type)),
    }
}

impl<'a> StructArgs<'a> {
    fn lookup(&self, key: &str) -> Vec<&'a [u8]> {
        // Go matches the exact name first, otherwise case-insensitively (per member)
        let lower = key.to_lowercase();
        self.members.iter().filter(|(k, _)| k == key || k.to_lowercase() == lower).map(|(_, v)| *v).collect()
    }

    /// Decodes the field `key` of type `T`. `custom` is true for Go types with their own
    /// `UnmarshalJSON` (their errors abort the decoding at once); builtin type errors are saved
    /// and the decoding goes on, the first one being reported at the end (see [`finish`]).
    /// `null` yields `None` (a Go pointer is reset, a plain field is left alone).
    pub fn get<T: RpcArg>(&mut self, key: &str, custom: bool) -> Result<Option<T>, String> {
        self.get_as(key, custom, None)
    }

    /// [`get`](Self::get) for a Go named type whose underlying type is `T` (`type_name` is
    /// the name Go prints in the error).
    pub fn get_as<T: RpcArg>(&mut self, key: &str, custom: bool, type_name: Option<&str>) -> Result<Option<T>, String> {
        let mut out = None;
        for raw in self.lookup(key) {
            if skip_ws(raw, 0) < raw.len() && raw[skip_ws(raw, 0)] == b'n' {
                out = None;
                continue;
            }
            match T::decode(raw) {
                Ok(v) => out = Some(v),
                Err(e) => {
                    let e = self.with_context(&e, key, type_name);
                    if custom {
                        return Err(e);
                    }
                    if self.saved.is_none() {
                        self.saved = Some(e);
                    }
                }
            }
        }
        Ok(out)
    }

    /// `d.addErrorContext`: a type error of a field names the struct and the field.
    fn with_context(&self, e: &str, key: &str, type_name: Option<&str>) -> String {
        const MID: &str = " into Go value of type ";
        if e.starts_with("json: cannot unmarshal ") {
            if let Some(p) = e.find(MID) {
                return format!("{} into Go struct field {}.{} of type {}", &e[..p], self.ty, key, type_name.unwrap_or(&e[p + MID.len()..]));
            }
        }
        e.to_string()
    }

    /// The error saved while decoding (reported once the whole object has been read).
    pub fn finish(self) -> Result<(), String> {
        match self.saved {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}
