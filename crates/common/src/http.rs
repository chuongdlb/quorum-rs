//! Port of `common/http/config.go`: connection settings of the private transaction manager
//! client. The HTTP/unix-socket client construction of `client.go`, `transport.go` and
//! `certificate.go` (which build a `private/engine` client and TLS roots) is not part of this
//! crate; see the crate gaps.


pub const NO_CONNECTION: &str = "none";
pub const UNIX_DOMAIN_SOCKET_CONNECTION: &str = "unix";
pub const HTTP_CONNECTION: &str = "http";

pub const TLS_OFF: &str = "off";
pub const TLS_STRICT: &str = "strict";

/// Go `http.Config`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// Connection type is not loaded from TOML.
    pub connection_type: String,
    /// Filename for unix domain socket.
    pub socket: String,
    /// Directory for unix domain socket.
    pub work_dir: String,
    /// Transaction manager URL for HTTP connection.
    pub http_url: String,
    /// Timeout for overall client call (seconds), zero means timeout disabled.
    pub timeout: u64,
    /// Timeout for connecting to unix socket (seconds).
    pub dial_timeout: u64,
    /// Timeout for idle http connection (seconds), zero means timeout disabled.
    pub http_idle_conn_timeout: u64,
    /// Size of http connection write buffer (bytes), if zero then uses transport default.
    pub http_write_buffer_size: i64,
    /// Size of http connection read buffer (bytes), if zero then uses transport default.
    pub http_read_buffer_size: i64,
    /// Whether TLS is enabled on HTTP connection (`"off"` or `"strict"`).
    pub tls_mode: String,
    /// Path to file containing certificate for root CA (defaults to host's certificates).
    pub tls_root_ca: String,
    /// Path to file containing client certificate (or chain of certs).
    pub tls_client_cert: String,
    /// Path to file containing client's private key.
    pub tls_client_key: String,
    /// If true then does not verify that server certificate is CA signed.
    pub tls_insecure_skip_verify: bool,
}

/// Go `NoConnectionConfig`.
pub fn no_connection_config() -> Config {
    Config { connection_type: NO_CONNECTION.into(), tls_mode: TLS_OFF.into(), ..Config::default() }
}

/// Go `DefaultConfig`.
pub fn default_config() -> Config {
    Config {
        timeout: 5,
        dial_timeout: 1,
        http_idle_conn_timeout: 10,
        tls_mode: TLS_OFF.into(),
        ..Config::default()
    }
}

/// Go `IsSocketConfigured`.
pub fn is_socket_configured(cfg: &Config) -> bool {
    cfg.connection_type == UNIX_DOMAIN_SOCKET_CONNECTION
}

/// Go `FetchConfigOrIgnore`: `""` or `"ignore"` (any case) mean no connection; otherwise
/// the path of an ipc socket or a TOML config file.
pub fn fetch_config_or_ignore(path: &str) -> Result<Config, String> {
    if path.is_empty() || path.eq_ignore_ascii_case("ignore") {
        return Ok(no_connection_config());
    }
    fetch_config(path)
}

/// Go `FetchConfig`: accepts a path to an ipc file or a path to a config file and returns the
/// full configuration for that type of connection.
pub fn fetch_config(path: &str) -> Result<Config, String> {
    let info = std::fs::symlink_metadata(path).map_err(|e| {
        format!(
            "unable to check whether connection details are specified as a config file or ipc file '{path}', due to: {}",
            go_path_error("lstat", path, &e)
        )
    })?;
    use std::os::unix::fs::FileTypeExt;
    if info.file_type().is_socket() {
        let mut cfg = default_config();
        cfg.connection_type = UNIX_DOMAIN_SOCKET_CONNECTION.into();
        let (dir, file) = crate::path::split(path);
        cfg.work_dir = dir.to_string();
        cfg.socket = file.to_string();
        Ok(cfg)
    } else {
        load_config_file(path).map_err(|e| format!("error reading config from '{path}' due to: {e}"))
    }
}

/// Go `LoadConfigFile`: the TOML file over [`default_config`]. Field names match the TOML
/// keys case-insensitively (BurntSushi/toml behaviour); unknown keys are ignored.
pub fn load_config_file(path: &str) -> Result<Config, String> {
    let mut cfg = default_config();
    let text = std::fs::read(path).map_err(|e| go_path_error("open", path, &e))?;
    let text = String::from_utf8(text).map_err(|e| format!("toml: {e}"))?;
    decode_toml(&text, &mut cfg)?;
    cfg.tls_mode = cfg.tls_mode.to_lowercase();

    if !cfg.socket.is_empty() {
        cfg.connection_type = UNIX_DOMAIN_SOCKET_CONNECTION.into();
    } else if !cfg.http_url.is_empty() {
        cfg.connection_type = HTTP_CONNECTION.into();
    } else {
        return Err("either Socket or HTTP connection must be specified in config file".into());
    }
    Ok(cfg)
}

/// Go `%T` of a decoded TOML value (BurntSushi/toml v0.3.1 value types).
fn go_toml_type(v: &toml::Value) -> &'static str {
    match v {
        toml::Value::String(_) => "string",
        toml::Value::Integer(_) => "int64",
        toml::Value::Float(_) => "float64",
        toml::Value::Boolean(_) => "bool",
        toml::Value::Datetime(_) => "time.Time",
        toml::Value::Array(a) if !a.is_empty() && a.iter().all(|x| x.is_table()) => "[]map[string]interface {}",
        toml::Value::Array(_) => "[]interface {}",
        toml::Value::Table(_) => "map[string]interface {}",
    }
}

fn badtype(expected: &str, v: &toml::Value) -> String {
    format!("toml: cannot load TOML value of type {} into a Go {expected}", go_toml_type(v))
}

fn want_string(v: &toml::Value) -> Result<String, String> {
    v.as_str().map(str::to_string).ok_or_else(|| badtype("string", v))
}

fn want_int(v: &toml::Value) -> Result<i64, String> {
    v.as_integer().ok_or_else(|| badtype("integer", v))
}

fn want_bool(v: &toml::Value) -> Result<bool, String> {
    v.as_bool().ok_or_else(|| badtype("boolean", v))
}

fn fold_eq(a: &str, b: &str) -> bool {
    a.chars().flat_map(char::to_lowercase).eq(b.chars().flat_map(char::to_lowercase))
}

/// Decodes the TOML document into `cfg` the way BurntSushi/toml does for the `Config` struct.
fn decode_toml(text: &str, cfg: &mut Config) -> Result<(), String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| format!("toml: {}", e.message()))?;
    const FIELDS: [&str; 13] = [
        "Socket",
        "WorkDir",
        "HttpUrl",
        "Timeout",
        "DialTimeout",
        "HttpIdleConnTimeout",
        "HttpWriteBufferSize",
        "HttpReadBufferSize",
        "TlsMode",
        "TlsRootCA",
        "TlsClientCert",
        "TlsClientKey",
        "TlsInsecureSkipVerify",
    ];
    for (key, v) in &table {
        let name = FIELDS
            .iter()
            .find(|f| **f == key.as_str())
            .or_else(|| FIELDS.iter().find(|f| fold_eq(f, key)));
        let Some(name) = name else { continue };
        match *name {
            "Socket" => cfg.socket = want_string(v)?,
            "WorkDir" => cfg.work_dir = want_string(v)?,
            "HttpUrl" => cfg.http_url = want_string(v)?,
            // Go `uint`: no bounds check, negative values wrap.
            "Timeout" => cfg.timeout = want_int(v)? as u64,
            "DialTimeout" => cfg.dial_timeout = want_int(v)? as u64,
            "HttpIdleConnTimeout" => cfg.http_idle_conn_timeout = want_int(v)? as u64,
            "HttpWriteBufferSize" => cfg.http_write_buffer_size = want_int(v)?,
            "HttpReadBufferSize" => cfg.http_read_buffer_size = want_int(v)?,
            "TlsMode" => cfg.tls_mode = want_string(v)?,
            "TlsRootCA" => cfg.tls_root_ca = want_string(v)?,
            "TlsClientCert" => cfg.tls_client_cert = want_string(v)?,
            "TlsClientKey" => cfg.tls_client_key = want_string(v)?,
            "TlsInsecureSkipVerify" => cfg.tls_insecure_skip_verify = want_bool(v)?,
            _ => unreachable!(),
        }
    }
    Ok(())
}

/// Go `*fs.PathError` text: `<op> <path>: <errno text>`.
pub fn go_path_error(op: &str, path: &str, e: &std::io::Error) -> String {
    format!("{op} {path}: {}", go_errno_text(e))
}

/// Go `syscall.Errno.Error()` text for an I/O error (lower-cased libc message).
pub fn go_errno_text(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(code) => {
            // SAFETY: strerror returns a pointer to a static NUL-terminated string.
            let msg = unsafe { std::ffi::CStr::from_ptr(libc::strerror(code)) }.to_string_lossy().into_owned();
            let mut chars = msg.chars();
            match chars.next() {
                Some(c) => c.to_lowercase().collect::<String>() + chars.as_str(),
                None => msg,
            }
        }
        None => e.to_string(),
    }
}

impl Config {
    /// Go `Validate`.
    pub fn validate(&self) -> Result<(), String> {
        match self.connection_type.as_str() {
            "" | NO_CONNECTION => {}
            UNIX_DOMAIN_SOCKET_CONNECTION => {
                if self.socket.is_empty() {
                    return Err("ipc file configuration is missing for private transaction manager connection".into());
                }
                if !self.http_url.is_empty() {
                    return Err("HTTP URL and unix ipc file cannot both be specified for private transaction manager connection".into());
                }
                if self.tls_mode != TLS_OFF {
                    return Err("TLS is not supported over unix domain socket for private transaction manager connection".into());
                }
            }
            HTTP_CONNECTION => {
                if !self.socket.is_empty() {
                    return Err("HTTP URL and unix ipc file cannot both be specified for private transaction manager connection".into());
                }
                if self.http_url.is_empty() {
                    return Err("URL configuration is missing for private transaction manager HTTP connection".into());
                }
                match self.tls_mode.as_str() {
                    TLS_OFF => {}
                    TLS_STRICT => {
                        if !self.http_url.to_lowercase().contains("https") {
                            return Err("connection is configured with TLS but HTTPS url is not specified".into());
                        }
                        if self.tls_client_cert.is_empty() != self.tls_client_key.is_empty() {
                            return Err("invalid details for HTTP connection with TLS, configuration must specify both clientCert and clientKey, or neither one".into());
                        }
                    }
                    _ => return Err("invalid value for TLS mode in config file, must be either OFF or STRICT".into()),
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Go `SetSocket`.
    pub fn set_socket(&mut self, socket_path: &str) {
        self.connection_type = UNIX_DOMAIN_SOCKET_CONNECTION.into();
        let (work_dir, socket_filename) = crate::path::split(socket_path);
        if !work_dir.is_empty() {
            self.work_dir = work_dir.to_string();
        }
        self.socket = socket_filename.to_string();
    }

    /// Go `SetHttpUrl`.
    pub fn set_http_url(&mut self, http_url: &str) {
        self.connection_type = HTTP_CONNECTION.into();
        self.http_url = http_url.to_string();
    }

    pub fn set_timeout(&mut self, timeout: u64) {
        self.timeout = timeout;
    }

    pub fn set_dial_timeout(&mut self, dial_timeout: u64) {
        self.dial_timeout = dial_timeout;
    }

    pub fn set_http_idle_conn_timeout(&mut self, v: u64) {
        self.http_idle_conn_timeout = v;
    }

    pub fn set_http_write_buffer_size(&mut self, v: i64) {
        self.http_write_buffer_size = v;
    }

    pub fn set_http_read_buffer_size(&mut self, v: i64) {
        self.http_read_buffer_size = v;
    }

    pub fn set_tls_mode(&mut self, v: &str) {
        self.tls_mode = v.to_string();
    }

    pub fn set_tls_root_ca(&mut self, v: &str) {
        self.tls_root_ca = v.to_string();
    }

    pub fn set_tls_client_cert(&mut self, v: &str) {
        self.tls_client_cert = v.to_string();
    }

    pub fn set_tls_client_key(&mut self, v: &str) {
        self.tls_client_key = v.to_string();
    }

    pub fn set_tls_insecure_skip_verify(&mut self, v: bool) {
        self.tls_insecure_skip_verify = v;
    }
}

