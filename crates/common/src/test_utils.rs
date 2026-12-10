//! Port of `common/test_utils.go`.

use serde::de::DeserializeOwned;

/// Go `common.LoadJSON`: reads `file` and unmarshals its content. Error texts follow Go:
/// `JSON syntax error at <file>:<line>: <err>` and `JSON unmarshal error in <file>: <err>`;
/// I/O errors are returned as the OS error text.
pub fn load_json<T: DeserializeOwned>(file: &str) -> Result<T, String> {
    let content = std::fs::read(file).map_err(|e| e.to_string())?;
    serde_json::from_slice(&content).map_err(|e| {
        if e.is_syntax() || e.is_eof() {
            format!("JSON syntax error at {}:{}: {}", file, e.line(), e)
        } else {
            format!("JSON unmarshal error in {}: {}", file, e)
        }
    })
}
