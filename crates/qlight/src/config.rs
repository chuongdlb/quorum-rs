//! Port of `qlight/config.go`: the TLS configuration of the qlight P2P transport and RPC client.
//!
//! Go builds one `*tls.Config` that serves both roles (client and server). rustls has separate
//! configurations, so [`new_tls_config`] returns both; a role whose inputs are missing (a server
//! without certificates, a client that was not given a server name) fails at connection time as in
//! Go.
//!
//! Differences to Go (also listed in the crate documentation):
//! * the cipher suites rustls (ring) implements are the six `ECDHE` AEAD suites of Go's list; the
//!   other names of Go's list (`RSA` key exchange, `CBC`, `RC4`, `3DES`) are rejected with an error
//!   at configuration time, where Go accepts them;
//! * TLS 1.3 suites are always enabled (as in Go, where `CipherSuites` only affects TLS 1.2 and
//!   older); TLS 1.0 and 1.1 are not available.

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring, CryptoProvider};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, DigitallySignedStruct, DistinguishedName, RootCertStore, ServerConfig, SignatureScheme, SupportedCipherSuite};
use std::sync::Arc;

/// Go `qlight.TLSConfig`.
#[derive(Clone, Debug, Default)]
pub struct TlsConfig {
    pub ca_cert_file_name: String,
    pub client_ca_cert_file_name: String,
    /// Go `tls.ClientAuthType` (0 to 4)
    pub client_auth: i32,
    pub cert_file_name: String,
    pub key_file_name: String,
    pub insecure_skip_verify: bool,
    /// comma separated list of cipher suite names
    pub cipher_suites: String,
    pub server_name: String,
}

/// What Go's single `*tls.Config` holds, split by role.
pub struct TlsConfigs {
    pub client: Arc<ClientConfig>,
    /// `None` if no certificate was configured: such a Go config cannot accept connections
    /// ("tls: no certificates configured")
    pub server: Option<Arc<ServerConfig>>,
    pub server_name: String,
}

impl TlsConfigs {
    /// The value for `quorum_p2p::qlight_transport::set_qlight_tls_config`.
    pub fn into_p2p(self) -> quorum_p2p::qlight_transport::QlightTlsConfig {
        quorum_p2p::qlight_transport::QlightTlsConfig { client: Some(self.client), server: self.server, server_name: self.server_name }
    }
}

/// Go `InsecureSkipVerify`: accepts any server certificate (the handshake signature is still
/// checked, as Go does).
#[derive(Debug)]
struct NoVerify(Arc<CryptoProvider>);

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Go `RequestClientCert` (1) and `RequireAnyClientCert` (2): a certificate is requested (and for
/// 2 required) but its chain is not verified, only the proof of possession of its key.
#[derive(Debug)]
struct AnyClientCert {
    provider: Arc<CryptoProvider>,
    mandatory: bool,
}

impl ClientCertVerifier for AnyClientCert {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: UnixTime) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn client_auth_mandatory(&self) -> bool {
        self.mandatory
    }

    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// Go `security.supportedCipherSuites` names mapped to rustls suites (`None`: Go accepts the
/// name, this build cannot offer it).
fn cipher_suite(name: &str) -> Result<Option<SupportedCipherSuite>, String> {
    use ring::cipher_suite as cs;
    Ok(match name {
        "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256" => Some(cs::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256),
        "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256" => Some(cs::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256),
        "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384" => Some(cs::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384),
        "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384" => Some(cs::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384),
        "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305" => Some(cs::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256),
        "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305" => Some(cs::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256),
        "TLS_RSA_WITH_RC4_128_SHA"
        | "TLS_RSA_WITH_3DES_EDE_CBC_SHA"
        | "TLS_RSA_WITH_AES_128_CBC_SHA"
        | "TLS_RSA_WITH_AES_256_CBC_SHA"
        | "TLS_RSA_WITH_AES_128_CBC_SHA256"
        | "TLS_RSA_WITH_AES_128_GCM_SHA256"
        | "TLS_RSA_WITH_AES_256_GCM_SHA384"
        | "TLS_ECDHE_ECDSA_WITH_RC4_128_SHA"
        | "TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA"
        | "TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA"
        | "TLS_ECDHE_RSA_WITH_RC4_128_SHA"
        | "TLS_ECDHE_RSA_WITH_3DES_EDE_CBC_SHA"
        | "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA"
        | "TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA"
        | "TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA256"
        | "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA256" => None,
        // Go: `fmt.Errorf("not supported cipher suite %s", cs)`
        other => return Err(format!("not supported cipher suite {other}")),
    })
}

fn provider(cipher_suites: &str) -> Result<Arc<CryptoProvider>, String> {
    let mut p = ring::default_provider();
    // Go: strings.FieldsFunc(config.CipherSuites, r == ',') then TrimSpace of each
    let names: Vec<&str> = cipher_suites.split(',').filter(|s| !s.is_empty()).collect();
    if !names.is_empty() {
        let mut chosen = Vec::new();
        for n in names {
            let n = n.trim();
            match cipher_suite(n)? {
                Some(s) => chosen.push(s),
                None => return Err(format!("cipher suite {n} is not available in this implementation (rustls)")),
            }
        }
        // the TLS 1.3 suites cannot be configured in Go and stay enabled
        let mut all: Vec<SupportedCipherSuite> = p.cipher_suites.iter().copied().filter(|s| matches!(s, SupportedCipherSuite::Tls13(_))).collect();
        all.extend(chosen);
        p.cipher_suites = all;
    }
    Ok(Arc::new(p))
}

/// Go `x509.SystemCertPool()` plus `AppendCertsFromPEM(file)`.
fn pool(file: &str) -> Result<RootCertStore, String> {
    let mut roots = RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for c in native.certs {
        let _ = roots.add(c);
    }
    let pem = std::fs::read(file).map_err(|e| e.to_string())?;
    // AppendCertsFromPEM ignores what is not a certificate
    for c in rustls_pemfile::certs(&mut pem.as_slice()).flatten() {
        let _ = roots.add(c);
    }
    Ok(roots)
}

/// Go `tls.LoadX509KeyPair`.
fn load_key_pair(cert: &str, key: &str) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), String> {
    let cert_pem = std::fs::read(cert).map_err(|e| e.to_string())?;
    let key_pem = std::fs::read(key).map_err(|e| e.to_string())?;
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_pem.as_slice()).collect::<Result<_, _>>().map_err(|e| e.to_string())?;
    if certs.is_empty() {
        return Err("tls: failed to find any PEM data in certificate input".to_string());
    }
    let key = rustls_pemfile::private_key(&mut key_pem.as_slice()).map_err(|e| e.to_string())?.ok_or_else(|| "tls: failed to find any PEM data in key input".to_string())?;
    Ok((certs, key))
}

/// Go `NewTLSConfig`.
pub fn new_tls_config(config: &TlsConfig) -> Result<TlsConfigs, String> {
    let provider = provider(&config.cipher_suites)?;
    let versions = rustls::ALL_VERSIONS;
    if config.insecure_skip_verify {
        let client = ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(versions)
            .map_err(|e| e.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerify(provider.clone())))
            .with_no_client_auth();
        // Go: `&tls.Config{InsecureSkipVerify: true}`, nothing else (no certificates, no server name)
        let server = None;
        return Ok(TlsConfigs { client: Arc::new(client), server, server_name: String::new() });
    }
    let roots = if config.ca_cert_file_name.is_empty() {
        // nil RootCAs: the system pool
        let mut r = RootCertStore::empty();
        for c in rustls_native_certs::load_native_certs().certs {
            let _ = r.add(c);
        }
        r
    } else {
        pool(&config.ca_cert_file_name)?
    };

    let client_verifier: Option<Arc<dyn ClientCertVerifier>> = if config.client_ca_cert_file_name.is_empty() {
        None
    } else {
        let client_roots = pool(&config.client_ca_cert_file_name)?;
        if !(0..=4).contains(&config.client_auth) {
            return Err(format!("Invalid ClientAuth value: {}", config.client_auth));
        }
        match config.client_auth {
            0 => None, // NoClientCert
            1 => Some(Arc::new(AnyClientCert { provider: provider.clone(), mandatory: false })),
            2 => Some(Arc::new(AnyClientCert { provider: provider.clone(), mandatory: true })),
            3 => Some(WebPkiClientVerifier::builder_with_provider(Arc::new(client_roots), provider.clone()).allow_unauthenticated().build().map_err(|e| e.to_string())?),
            _ => Some(WebPkiClientVerifier::builder_with_provider(Arc::new(client_roots), provider.clone()).build().map_err(|e| e.to_string())?),
        }
    };

    let keypair = if !config.cert_file_name.is_empty() && !config.key_file_name.is_empty() { Some(load_key_pair(&config.cert_file_name, &config.key_file_name)?) } else { None };

    let builder = ClientConfig::builder_with_provider(provider.clone()).with_protocol_versions(versions).map_err(|e| e.to_string())?.with_root_certificates(roots);
    let client = match &keypair {
        Some((chain, key)) => builder.with_client_auth_cert(chain.clone(), key.clone_key()).map_err(|e| e.to_string())?,
        None => builder.with_no_client_auth(),
    };
    let server = match keypair {
        Some((chain, key)) => {
            let b = ServerConfig::builder_with_provider(provider.clone()).with_protocol_versions(versions).map_err(|e| e.to_string())?;
            let b = match client_verifier {
                Some(v) => b.with_client_cert_verifier(v),
                None => b.with_no_client_auth(),
            };
            Some(Arc::new(b.with_single_cert(chain, key).map_err(|e| e.to_string())?))
        }
        None => None,
    };
    Ok(TlsConfigs { client: Arc::new(client), server, server_name: config.server_name.clone() })
}
