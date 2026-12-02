//! Go's `context.Context` as used by the RPC layer: cancellation with an optional deadline,
//! plus the call-scoped values the server exposes to callbacks (`NotifierFromContext`,
//! `ClientFromContext`, the Quorum PSI and pre-authenticated token, the request ID).

use crate::client::Client;
use crate::error::{ContextError, Error};
use crate::security::{HttpCredentialsProviderFunc, PreAuthenticatedToken, PsiProviderFunc};
use crate::subscription::Notifier;
use quorum_types::PrivateStateIdentifier;
use std::sync::Arc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Cancellation and deadline, like Go `context.Context` for the purposes of this package.
#[derive(Clone)]
pub struct Context {
    token: CancellationToken,
    deadline: Option<Instant>,
    credentials_provider: Option<HttpCredentialsProviderFunc>,
    psi_provider: Option<PsiProviderFunc>,
}

impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("cancelled", &self.token.is_cancelled())
            .field("deadline", &self.deadline)
            .field("credentials_provider", &self.credentials_provider.is_some())
            .field("psi_provider", &self.psi_provider.is_some())
            .finish()
    }
}

/// The cancel function returned by [`Context::with_cancel`] and friends.
#[derive(Clone, Debug)]
pub struct CancelFunc(CancellationToken);

impl CancelFunc {
    pub fn cancel(&self) {
        self.0.cancel();
    }
}

impl Context {
    /// Go `context.Background()`.
    pub fn background() -> Context {
        Context { token: CancellationToken::new(), deadline: None, credentials_provider: None, psi_provider: None }
    }

    /// Go `context.WithCancel`.
    pub fn with_cancel(&self) -> (Context, CancelFunc) {
        let child = self.token.child_token();
        (Context { token: child.clone(), ..self.clone() }, CancelFunc(child))
    }

    /// Go `context.WithTimeout`.
    pub fn with_timeout(&self, d: std::time::Duration) -> (Context, CancelFunc) {
        self.with_deadline(Instant::now() + d)
    }

    /// Go `context.WithDeadline`.
    pub fn with_deadline(&self, deadline: Instant) -> (Context, CancelFunc) {
        let child = self.token.child_token();
        let deadline = match self.deadline {
            Some(d) if d < deadline => d,
            _ => deadline,
        };
        (Context { token: child.clone(), deadline: Some(deadline), ..self.clone() }, CancelFunc(child))
    }

    /// Go `ctx.Deadline()`.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Go `ctx.Err()`.
    pub fn err(&self) -> Option<ContextError> {
        if self.token.is_cancelled() {
            return Some(ContextError::Canceled);
        }
        match self.deadline {
            Some(d) if Instant::now() >= d => Some(ContextError::DeadlineExceeded),
            _ => None,
        }
    }

    /// Resolves when the context is canceled or its deadline passes (Go `<-ctx.Done()`).
    pub async fn done(&self) {
        match self.deadline {
            Some(d) => {
                tokio::select! {
                    _ = self.token.cancelled() => {}
                    _ = tokio::time::sleep_until(d) => {}
                }
            }
            None => self.token.cancelled().await,
        }
    }

    /// Go `WithCredentialsProvider(ctx, f)`.
    pub fn with_credentials_provider(&self, f: HttpCredentialsProviderFunc) -> Context {
        Context { credentials_provider: Some(f), ..self.clone() }
    }

    /// Go `CredentialsProviderFromContext`.
    pub fn credentials_provider(&self) -> Option<HttpCredentialsProviderFunc> {
        self.credentials_provider.clone()
    }

    /// Go `WithPSIProvider(ctx, f)`.
    pub fn with_psi_provider(&self, f: PsiProviderFunc) -> Context {
        Context { psi_provider: Some(f), ..self.clone() }
    }

    /// Go `PSIProviderFromContext`.
    pub fn psi_provider(&self) -> Option<PsiProviderFunc> {
        self.psi_provider.clone()
    }

    /// `Err` with the context error if the context is already done.
    pub(crate) fn check(&self) -> Result<(), Error> {
        match self.err() {
            Some(e) => Err(Error::Context(e)),
            None => Ok(()),
        }
    }
}

impl Default for Context {
    fn default() -> Self {
        Context::background()
    }
}

/// The values the HTTP server puts into the request context (`"remote"`, `"scheme"`,
/// `"local"`, `"User-Agent"`, `"Origin"`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HttpMeta {
    pub remote: String,
    pub scheme: String,
    pub local: String,
    pub user_agent: Option<String>,
    pub origin: Option<String>,
}

/// The context handed to RPC callbacks. It carries what Go callbacks read from `ctx`.
#[derive(Clone)]
pub struct CallContext {
    pub(crate) ctx: Context,
    pub(crate) id: Option<Arc<Vec<u8>>>,
    pub(crate) psi: Option<PrivateStateIdentifier>,
    pub(crate) token: Option<Arc<PreAuthenticatedToken>>,
    pub(crate) notifier: Option<Arc<Notifier>>,
    pub(crate) client: Option<Client>,
    pub(crate) http: Option<Arc<HttpMeta>>,
}

impl CallContext {
    pub(crate) fn new(ctx: Context) -> CallContext {
        CallContext { ctx, id: None, psi: None, token: None, notifier: None, client: None, http: None }
    }

    /// A call context for invoking an API callback in process on behalf of one private state
    /// (Go: a client attached with `node.AttachWithPSI(psi)` puts the PSI in the context of the
    /// call; here the callback is invoked directly). `psi` of `None` is a call without one.
    pub fn in_process(ctx: Context, psi: Option<PrivateStateIdentifier>) -> CallContext {
        CallContext { psi, ..CallContext::new(ctx) }
    }

    /// A call context that is never canceled and carries no values (for direct invocation of
    /// callbacks in tests).
    pub fn background() -> CallContext {
        CallContext::new(Context::background())
    }

    /// The cancellation context of the call. It is canceled when the connection closes.
    pub fn context(&self) -> &Context {
        &self.ctx
    }

    /// Go `<-ctx.Done()`.
    pub async fn done(&self) {
        self.ctx.done().await
    }

    /// Go `ctx.Err()`.
    pub fn err(&self) -> Option<ContextError> {
        self.ctx.err()
    }

    /// Quorum: the request ID as raw JSON (Go `ctx.Value("id")`).
    pub fn request_id(&self) -> Option<&[u8]> {
        self.id.as_ref().map(|v| v.as_slice())
    }

    /// Quorum: Go `PrivateStateIdentifierFromContext`.
    pub fn private_state_identifier(&self) -> Option<&PrivateStateIdentifier> {
        self.psi.as_ref()
    }

    /// Quorum: Go `PreauthenticatedTokenFromContext`.
    pub fn preauthenticated_token(&self) -> Option<&Arc<PreAuthenticatedToken>> {
        self.token.as_ref()
    }

    /// Go `NotifierFromContext`; `None` when the call is not made over a connection that
    /// supports subscriptions or the method is not invoked through `*_subscribe`.
    pub fn notifier(&self) -> Option<Arc<Notifier>> {
        self.notifier.clone()
    }

    /// Go `ClientFromContext`: the client of the connection, usable for reverse calls.
    pub fn client(&self) -> Option<Client> {
        self.client.clone()
    }

    /// The HTTP request values of the HTTP transport.
    pub fn http(&self) -> Option<&HttpMeta> {
        self.http.as_deref()
    }
}
