//! Port of `rpc/ipc.go`, `rpc/ipc_unix.go` and `rpc/stdio.go`: unix domain socket listener
//! and dialer, and the stdio/IO transport.

use crate::client::{Client, ReconnectFn};
use crate::codec::{Codec, StreamCodec};
use crate::context::Context;
use crate::error::Error;
use crate::security::resolve_psi_provider;
use crate::server::Listener;
use async_trait::async_trait;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{UnixListener, UnixStream};
use tokio_util::sync::CancellationToken;

/// Go `max_path_size` (`sizeof(sockaddr_un.sun_path)`).
#[cfg(target_os = "macos")]
pub const MAX_PATH_SIZE: usize = 104;
#[cfg(not(target_os = "macos"))]
pub const MAX_PATH_SIZE: usize = 108;

/// A unix socket listener (Go `*net.UnixListener`): closing it unlinks the socket file and
/// makes pending and later `accept` calls fail.
pub struct IpcListener {
    inner: UnixListener,
    path: String,
    closed: CancellationToken,
}

impl IpcListener {
    /// Closes the listener (Go `Listener.Close`).
    pub fn close(&self) {
        if !self.closed.is_cancelled() {
            self.closed.cancel();
            let _ = std::fs::remove_file(&self.path);
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

#[async_trait]
impl Listener for IpcListener {
    async fn accept(&self) -> std::io::Result<Arc<dyn Codec>> {
        tokio::select! {
            r = self.inner.accept() => {
                let (s, _) = r?;
                Ok(Arc::new(StreamCodec::from_unix(s)) as Arc<dyn Codec>)
            }
            _ = self.closed.cancelled() => Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "use of closed network connection",
            )),
        }
    }
}

/// Go `ipcListen`: creates a unix socket on the given endpoint.
pub fn ipc_listen(endpoint: &str) -> Result<IpcListener, Error> {
    if endpoint.len() > MAX_PATH_SIZE {
        log::warn!("The ipc endpoint is longer than {} characters.  endpoint={}", MAX_PATH_SIZE, endpoint);
    }

    // Ensure the IPC path exists and remove any previous leftover
    let dir = std::path::Path::new(endpoint).parent().filter(|p| !p.as_os_str().is_empty());
    let dir = dir.unwrap_or_else(|| std::path::Path::new("."));
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o751).create(dir).map_err(|e| Error::Io(go_mkdir_error(dir, &e)))?;
    }
    let _ = std::fs::remove_file(endpoint);
    let l = UnixListener::bind(endpoint).map_err(|e| Error::Io(format!("listen unix {}: bind: {}", endpoint, go_errno_text(&e))))?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(endpoint, std::fs::Permissions::from_mode(0o600));
    }
    Ok(IpcListener { inner: l, path: endpoint.to_string(), closed: CancellationToken::new() })
}

fn go_mkdir_error(dir: &std::path::Path, e: &std::io::Error) -> String {
    format!("mkdir {}: {}", dir.display(), go_errno_text(e))
}

/// The lower-case errno text Go prints (`syscall.Errno.Error`).
pub(crate) fn go_errno_text(e: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        NotFound => "no such file or directory".to_string(),
        PermissionDenied => "permission denied".to_string(),
        ConnectionRefused => "connection refused".to_string(),
        AddrInUse => "address already in use".to_string(),
        AlreadyExists => "file exists".to_string(),
        _ => {
            let s = e.to_string();
            // strip " (os error N)"
            let s = match s.rfind(" (os error") {
                Some(i) => s[..i].to_string(),
                None => s,
            };
            let mut c = s.chars();
            match c.next() {
                Some(f) => f.to_lowercase().chain(c).collect(),
                None => s,
            }
        }
    }
}

/// Go `newIPCConnection`: connects to a unix socket on the given endpoint.
pub async fn new_ipc_connection(ctx: &Context, endpoint: &str) -> Result<UnixStream, Error> {
    let connect = UnixStream::connect(endpoint);
    let res = tokio::select! {
        r = connect => r,
        _ = ctx.done() => return Err(Error::Other(format!(
            "dial unix {}: operation was canceled",
            endpoint
        ))),
    };
    res.map_err(|e| Error::Io(format!("dial unix {}: connect: {}", endpoint, go_errno_text(&e))))
}

/// Go `DialIPC`: creates a new IPC client that connects to the given endpoint (the full path
/// of a unix socket).
///
/// Quorum: the client is enriched with the PSI provider found in the context or the endpoint;
/// the IPC transport carries the PSI in the id field of the JSON messages.
pub async fn dial_ipc(ctx: &Context, endpoint: &str) -> Result<Client, Error> {
    let ctx = resolve_psi_provider(ctx, endpoint);
    let endpoint = endpoint.to_string();
    let connect: ReconnectFn = Arc::new(move |ctx| {
        let endpoint = endpoint.clone();
        Box::pin(async move {
            let conn = new_ipc_connection(&ctx, &endpoint).await?;
            Ok(Arc::new(StreamCodec::from_unix(conn)) as Arc<dyn Codec>)
        })
    });
    Client::new_client(&ctx, connect).await
}

/// Go `DialStdIO`: creates a client on stdin/stdout.
pub async fn dial_stdio(ctx: &Context) -> Result<Client, Error> {
    dial_io(ctx, tokio::io::stdin(), tokio::io::stdout()).await
}

/// Go `DialIO`: creates a client which uses the given IO channels. The channels can be used
/// by one connection only: a lost connection cannot be re-established.
pub async fn dial_io(
    ctx: &Context,
    input: impl AsyncRead + Send + Unpin + 'static,
    output: impl AsyncWrite + Send + Unpin + 'static,
) -> Result<Client, Error> {
    let io: Arc<Mutex<Option<(Box<dyn AsyncRead + Send + Unpin>, Box<dyn AsyncWrite + Send + Unpin>)>>> =
        Arc::new(Mutex::new(Some((Box::new(input), Box::new(output)))));
    let connect: ReconnectFn = Arc::new(move |_ctx| {
        let io = io.clone();
        Box::pin(async move {
            match io.lock().unwrap().take() {
                Some((r, w)) => Ok(Arc::new(StreamCodec::new(r, w, "/dev/stdin")) as Arc<dyn Codec>),
                None => Err(Error::Dead),
            }
        })
    });
    Client::new_client(ctx, connect).await
}
