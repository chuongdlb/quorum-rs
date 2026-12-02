//! Port of `rpc/service.go`: services, callbacks and the registry.
//!
//! Go discovers callbacks by reflection over a receiver's exported methods. Rust has no such
//! reflection, so a [`Service`] is assembled by registering closures; the rules of Go's
//! `suitableCallbacks` are encoded in the registration methods:
//!
//! * [`Service::method`]: arguments only, `Result<R, E>` return.
//! * [`Service::method_ctx`]: a leading [`CallContext`] (Go `context.Context`) argument.
//! * [`Service::async_method`]: like `method_ctx` but returning a future.
//! * [`Service::subscription`]: a context-first function returning a subscription.
//!
//! `Option<T>` parameters are optional at the end of the argument list (Go pointer types).
//! The method name is the registered name with its first letter lower-cased (`formatName`).

use crate::args::{arg_spec, RpcArg};
use crate::context::CallContext;
use crate::error::Error;
use crate::json::{go_marshal, ArgSpec};
use crate::subscription::Subscription;
use futures_util::future::BoxFuture;
use futures_util::FutureExt;
use serde::Serialize;
use std::any::Any;
use std::collections::HashMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};

pub(crate) type CallFn =
    Arc<dyn Fn(CallContext, Vec<Box<dyn Any + Send>>) -> BoxFuture<'static, Result<Vec<u8>, Error>> + Send + Sync>;

/// Go `callback`: a registered method.
pub struct Callback {
    pub(crate) arg_specs: Vec<ArgSpec>,
    pub(crate) is_subscribe: bool,
    pub(crate) fun: CallFn,
}

impl Callback {
    /// Go `callback.call`: invokes the callback, turning a panic into the error
    /// "method handler crashed".
    pub(crate) async fn call(&self, ctx: CallContext, method: &str, args: Vec<Box<dyn Any + Send>>) -> Result<Vec<u8>, Error> {
        let fun = self.fun.clone();
        // The callback is invoked inside the guarded future so that panics raised while the
        // function (not only its returned future) runs are caught.
        match AssertUnwindSafe(async move { fun(ctx, args).await }).catch_unwind().await {
            Ok(r) => r,
            Err(p) => {
                let msg = p
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| p.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "panic".to_string());
                log::error!("RPC method {} crashed: {}", method, msg);
                Err(Error::Other("method handler crashed".to_string()))
            }
        }
    }
}

/// Go `formatName`: converts the first character of the name to lowercase.
pub fn format_name(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) => c.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The methods and subscriptions of one service (what Go derives from a receiver).
#[derive(Clone)]
pub struct Service {
    type_name: String,
    callbacks: Vec<(String, Arc<Callback>)>,
}

impl Default for Service {
    fn default() -> Self {
        Service::new()
    }
}

fn marshal_result<R: Serialize>(r: R) -> Result<Vec<u8>, Error> {
    go_marshal(&r).map_err(Error::Other)
}

fn downcast_arg<T: 'static>(v: Box<dyn Any + Send>) -> Result<T, Error> {
    v.downcast::<T>().map(|b| *b).map_err(|_| Error::Other("argument type mismatch".to_string()))
}

/// A synchronous method without a context argument.
pub trait SyncHandler<Args>: Send + Sync + 'static {
    fn specs() -> Vec<ArgSpec>;
    fn call(&self, args: Vec<Box<dyn Any + Send>>) -> Result<Vec<u8>, Error>;
}

/// A synchronous method with a leading [`CallContext`].
pub trait CtxHandler<Args>: Send + Sync + 'static {
    fn specs() -> Vec<ArgSpec>;
    fn call(&self, ctx: CallContext, args: Vec<Box<dyn Any + Send>>) -> Result<Vec<u8>, Error>;
}

/// An asynchronous method with a leading [`CallContext`].
pub trait AsyncHandler<Args>: Send + Sync + 'static {
    fn specs() -> Vec<ArgSpec>;
    fn call(&self, ctx: CallContext, args: Vec<Box<dyn Any + Send>>) -> BoxFuture<'static, Result<Vec<u8>, Error>>;
}

/// Return types accepted by [`Service::subscription`].
pub trait SubscriptionRet: Serialize + Send + 'static {}
impl SubscriptionRet for Subscription {}
impl SubscriptionRet for Option<Subscription> {}

macro_rules! impl_handlers {
    ($($a:ident),*) => {
        #[allow(non_snake_case, unused_mut, unused_variables)]
        impl<Func, Ret, Err, $($a),*> SyncHandler<($($a,)*)> for Func
        where
            Func: Fn($($a),*) -> Result<Ret, Err> + Send + Sync + 'static,
            Ret: Serialize,
            Err: Into<Error>,
            $($a: RpcArg),*
        {
            fn specs() -> Vec<ArgSpec> {
                vec![$(arg_spec::<$a>()),*]
            }
            fn call(&self, args: Vec<Box<dyn Any + Send>>) -> Result<Vec<u8>, Error> {
                let mut it = args.into_iter();
                $(let $a: $a = downcast_arg(it.next().ok_or_else(|| Error::Other("missing argument".to_string()))?)?;)*
                match (self)($($a),*) {
                    Ok(v) => marshal_result(v),
                    Err(e) => Err(e.into()),
                }
            }
        }

        #[allow(non_snake_case, unused_mut, unused_variables)]
        impl<Func, Ret, Err, $($a),*> CtxHandler<($($a,)*)> for Func
        where
            Func: Fn(CallContext, $($a),*) -> Result<Ret, Err> + Send + Sync + 'static,
            Ret: Serialize,
            Err: Into<Error>,
            $($a: RpcArg),*
        {
            fn specs() -> Vec<ArgSpec> {
                vec![$(arg_spec::<$a>()),*]
            }
            fn call(&self, ctx: CallContext, args: Vec<Box<dyn Any + Send>>) -> Result<Vec<u8>, Error> {
                let mut it = args.into_iter();
                $(let $a: $a = downcast_arg(it.next().ok_or_else(|| Error::Other("missing argument".to_string()))?)?;)*
                match (self)(ctx, $($a),*) {
                    Ok(v) => marshal_result(v),
                    Err(e) => Err(e.into()),
                }
            }
        }

        #[allow(non_snake_case, unused_mut, unused_variables)]
        impl<Func, Fut, Ret, Err, $($a),*> AsyncHandler<($($a,)*)> for Func
        where
            Func: Fn(CallContext, $($a),*) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<Ret, Err>> + Send + 'static,
            Ret: Serialize + Send + 'static,
            Err: Into<Error>,
            $($a: RpcArg),*
        {
            fn specs() -> Vec<ArgSpec> {
                vec![$(arg_spec::<$a>()),*]
            }
            fn call(&self, ctx: CallContext, args: Vec<Box<dyn Any + Send>>) -> BoxFuture<'static, Result<Vec<u8>, Error>> {
                let mut it = args.into_iter();
                $(
                    let $a: $a = match it.next().ok_or_else(|| Error::Other("missing argument".to_string())).and_then(downcast_arg) {
                        Ok(v) => v,
                        Err(e) => return futures_util::future::ready(Err(e)).boxed(),
                    };
                )*
                let fut = (self)(ctx, $($a),*);
                async move {
                    match fut.await {
                        Ok(v) => marshal_result(v),
                        Err(e) => Err(e.into()),
                    }
                }
                .boxed()
            }
        }
    };
}

impl_handlers!();
impl_handlers!(A1);
impl_handlers!(A1, A2);
impl_handlers!(A1, A2, A3);
impl_handlers!(A1, A2, A3, A4);
impl_handlers!(A1, A2, A3, A4, A5);
impl_handlers!(A1, A2, A3, A4, A5, A6);
impl_handlers!(A1, A2, A3, A4, A5, A6, A7);
impl_handlers!(A1, A2, A3, A4, A5, A6, A7, A8);

impl Service {
    /// A new, empty service.
    pub fn new() -> Service {
        Service { type_name: "*rpc.Service".to_string(), callbacks: Vec::new() }
    }

    /// A new service whose Go type name (used in the registration error message) is given.
    pub fn named(type_name: impl Into<String>) -> Service {
        Service { type_name: type_name.into(), callbacks: Vec::new() }
    }

    fn push(&mut self, name: &str, cb: Callback) {
        let name = format_name(name);
        self.callbacks.retain(|(n, c)| !(n == &name && c.is_subscribe == cb.is_subscribe));
        self.callbacks.push((name, Arc::new(cb)));
    }

    /// Registers a plain method.
    pub fn method<Args, F: SyncHandler<Args>>(mut self, name: &str, f: F) -> Self {
        let f = Arc::new(f);
        self.push(
            name,
            Callback {
                arg_specs: F::specs(),
                is_subscribe: false,
                fun: Arc::new(move |_ctx, args| {
                    let f = f.clone();
                    futures_util::future::ready(f.call(args)).boxed()
                }),
            },
        );
        self
    }

    /// Registers a method whose first parameter is the [`CallContext`].
    pub fn method_ctx<Args, F: CtxHandler<Args>>(mut self, name: &str, f: F) -> Self {
        let f = Arc::new(f);
        self.push(
            name,
            Callback {
                arg_specs: F::specs(),
                is_subscribe: false,
                fun: Arc::new(move |ctx, args| {
                    let f = f.clone();
                    futures_util::future::ready(f.call(ctx, args)).boxed()
                }),
            },
        );
        self
    }

    /// Registers an asynchronous method whose first parameter is the [`CallContext`].
    pub fn async_method<Args, F: AsyncHandler<Args>>(mut self, name: &str, f: F) -> Self {
        let f = Arc::new(f);
        self.push(
            name,
            Callback {
                arg_specs: F::specs(),
                is_subscribe: false,
                fun: Arc::new(move |ctx, args| f.call(ctx, args)),
            },
        );
        self
    }

    /// Registers a subscription: an asynchronous, context-first function returning the
    /// subscription created through the call context's notifier.
    pub fn subscription<Args, F>(mut self, name: &str, f: F) -> Self
    where
        F: AsyncHandler<Args>,
    {
        let f = Arc::new(f);
        self.push(
            name,
            Callback {
                arg_specs: F::specs(),
                is_subscribe: true,
                fun: Arc::new(move |ctx, args| f.call(ctx, args)),
            },
        );
        self
    }

    /// Number of regular callbacks (not subscriptions).
    pub fn callback_count(&self) -> usize {
        self.callbacks.iter().filter(|(_, c)| !c.is_subscribe).count()
    }

    /// Number of subscription callbacks.
    pub fn subscription_count(&self) -> usize {
        self.callbacks.iter().filter(|(_, c)| c.is_subscribe).count()
    }
}

#[derive(Default)]
struct ServiceEntry {
    callbacks: HashMap<String, Arc<Callback>>,
    subscriptions: HashMap<String, Arc<Callback>>,
}

/// Go `serviceRegistry`.
#[derive(Default)]
pub struct ServiceRegistry {
    services: Mutex<HashMap<String, ServiceEntry>>,
}

impl ServiceRegistry {
    pub fn new() -> ServiceRegistry {
        ServiceRegistry::default()
    }

    /// Go `registerName`.
    pub fn register_name(&self, name: &str, svc: &Service) -> Result<(), Error> {
        if name.is_empty() {
            return Err(Error::Other(format!("no service name for type {}", svc.type_name)));
        }
        if svc.callbacks.is_empty() {
            return Err(Error::Other(format!(
                "service {} doesn't have any suitable methods/subscriptions to expose",
                svc.type_name
            )));
        }
        let mut services = self.services.lock().unwrap();
        let entry = services.entry(name.to_string()).or_default();
        for (n, cb) in &svc.callbacks {
            if cb.is_subscribe {
                entry.subscriptions.insert(n.clone(), cb.clone());
            } else {
                entry.callbacks.insert(n.clone(), cb.clone());
            }
        }
        Ok(())
    }

    /// Go `callback`: the callback of the given RPC method name (`namespace_method`).
    pub fn callback(&self, method: &str) -> Option<Arc<Callback>> {
        let (service, name) = method.split_once(crate::json::SERVICE_METHOD_SEPARATOR)?;
        self.services.lock().unwrap().get(service)?.callbacks.get(name).cloned()
    }

    /// Go `subscription`.
    pub fn subscription(&self, service: &str, name: &str) -> Option<Arc<Callback>> {
        self.services.lock().unwrap().get(service)?.subscriptions.get(name).cloned()
    }

    /// The registered service names.
    pub fn names(&self) -> Vec<String> {
        self.services.lock().unwrap().keys().cloned().collect()
    }

    /// Number of regular callbacks of a service (test helper mirroring
    /// `len(svc.callbacks)`).
    pub fn callback_count(&self, service: &str) -> Option<usize> {
        self.services.lock().unwrap().get(service).map(|s| s.callbacks.len())
    }

    /// Number of registered services.
    pub fn service_count(&self) -> usize {
        self.services.lock().unwrap().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_name_lowercases_first_letter() {
        assert_eq!(format_name("NoArgsRets"), "noArgsRets");
        assert_eq!(format_name("echo"), "echo");
        assert_eq!(format_name(""), "");
    }

    #[test]
    fn register_errors() {
        let reg = ServiceRegistry::new();
        let empty = Service::named("*rpc.testService");
        assert_eq!(
            reg.register_name("test", &empty).unwrap_err().to_string(),
            "service *rpc.testService doesn't have any suitable methods/subscriptions to expose"
        );
        assert_eq!(reg.register_name("", &empty).unwrap_err().to_string(), "no service name for type *rpc.testService");
        let svc = Service::new().method("Echo", |a: String| Ok::<_, Error>(a));
        reg.register_name("test", &svc).unwrap();
        assert!(reg.callback("test_echo").is_some());
        assert!(reg.callback("test_Echo").is_none());
        assert!(reg.callback("testecho").is_none());
        assert!(reg.callback("other_echo").is_none());
    }

    #[tokio::test]
    async fn callbacks_decode_and_marshal() {
        let svc = Service::new()
            .method("add", |a: i64, b: Option<i64>| Ok::<_, Error>(a + b.unwrap_or(10)))
            .async_method("later", |_ctx: CallContext, s: String| async move { Ok::<_, Error>(s.to_uppercase()) })
            .method("boom", || -> Result<(), Error> { panic!("kaboom") });
        let reg = ServiceRegistry::new();
        reg.register_name("t", &svc).unwrap();

        let cb = reg.callback("t_add").unwrap();
        let args = crate::json::parse_positional_arguments(Some(b"[1]"), &cb.arg_specs).unwrap();
        let out = cb.call(CallContext::background(), "t_add", args).await.unwrap();
        assert_eq!(out, b"11");

        let cb = reg.callback("t_later").unwrap();
        let args = crate::json::parse_positional_arguments(Some(b"[\"x<\"]"), &cb.arg_specs).unwrap();
        let out = cb.call(CallContext::background(), "t_later", args).await.unwrap();
        assert_eq!(out, b"\"X\\u003c\"");

        let cb = reg.callback("t_boom").unwrap();
        let e = cb.call(CallContext::background(), "t_boom", vec![]).await.unwrap_err();
        assert_eq!(e.to_string(), "method handler crashed");
    }
}
