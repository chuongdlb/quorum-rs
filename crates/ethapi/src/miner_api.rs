//! The miner related RPC services of `eth/api.go`: `PublicEthereumAPI` (`eth_etherbase`,
//! `eth_coinbase`, `eth_hashrate`), `PublicMinerAPI` (`eth_mining`) and `PrivateMinerAPI` (the
//! `miner` namespace).

use crate::backend::ApiError;
use crate::eth_api::err;
use quorum_common::hexutil::{Big, Uint64};
use quorum_common::Address;
use quorum_rpc::{Api, CallContext, Service};
use std::sync::Arc;

/// What the miner services need from the `eth.Ethereum` service.
pub trait MinerControl: Send + Sync {
    /// `Ethereum.Etherbase`
    fn etherbase(&self) -> Result<Address, String>;
    /// `Miner().Hashrate()`
    fn hashrate(&self) -> u64;
    /// `IsMining`
    fn is_mining(&self) -> bool;
    /// `StartMining(threads)`
    fn start_mining(&self, threads: i64) -> Result<(), String>;
    /// `StopMining`
    fn stop_mining(&self);
    /// `Miner().SetExtra`
    fn set_extra(&self, extra: &[u8]) -> Result<(), String>;
    /// the body of `PrivateMinerAPI.SetGasPrice`
    fn set_gas_price(&self, price: quorum_common::U256);
    /// `SetEtherbase`: false when the consensus mechanism does not allow it
    fn set_etherbase(&self, addr: Address) -> bool;
    /// `Miner().SetRecommitInterval` (milliseconds)
    fn set_recommit_interval_ms(&self, ms: i64);
}

#[derive(Clone)]
pub struct PublicEthereumApi(pub Arc<dyn MinerControl>);

impl PublicEthereumApi {
    pub fn etherbase(&self) -> Result<Address, ApiError> {
        self.0.etherbase().map_err(err)
    }
    pub fn service(self) -> Service {
        let (a, b, c) = (self.clone(), self.clone(), self.clone());
        Service::named("*eth.PublicEthereumAPI")
            .method("etherbase", move || a.etherbase())
            .method("coinbase", move || b.etherbase())
            .method("hashrate", move || Ok::<_, ApiError>(Uint64(c.0.hashrate())))
    }
}

#[derive(Clone)]
pub struct PublicMinerApi(pub Arc<dyn MinerControl>);

impl PublicMinerApi {
    pub fn service(self) -> Service {
        Service::named("*eth.PublicMinerAPI").method("mining", move || Ok::<_, ApiError>(self.0.is_mining()))
    }
}

#[derive(Clone)]
pub struct PrivateMinerApi(pub Arc<dyn MinerControl>);

impl PrivateMinerApi {
    pub fn service(self) -> Service {
        let mut s = Service::named("*eth.PrivateMinerAPI");
        macro_rules! reg {
            ($name:expr, $a:ident, $f:expr) => {{
                let $a = self.clone();
                s = s.method_ctx($name, $f);
            }};
        }
        reg!("start", a, move |_c: CallContext, threads: Option<i64>| {
            // threads == nil: the number of logical CPUs
            let n = threads.unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get() as i64).unwrap_or(1));
            a.0.start_mining(n).map_err(err)
        });
        reg!("stop", a, move |_c: CallContext| {
            a.0.stop_mining();
            Ok::<_, ApiError>(())
        });
        reg!("setExtra", a, move |_c: CallContext, extra: String| {
            a.0.set_extra(extra.as_bytes()).map_err(err)?;
            Ok::<_, ApiError>(true)
        });
        reg!("setGasPrice", a, move |_c: CallContext, p: Big| {
            // `(*big.Int)(&gasPrice)`; a negative or too large price cannot be represented
            let price = p.to_u256().unwrap_or_default();
            a.0.set_gas_price(price);
            Ok::<_, ApiError>(true)
        });
        reg!("setEtherbase", a, move |_c: CallContext, e: Address| Ok::<_, ApiError>(a.0.set_etherbase(e)));
        reg!("setRecommitInterval", a, move |_c: CallContext, i: i64| {
            a.0.set_recommit_interval_ms(i);
            Ok::<_, ApiError>(())
        });
        s
    }
}

/// The miner APIs of `Ethereum.APIs`: `eth` (etherbase, coinbase, hashrate), `eth` (mining) and
/// `miner`.
pub fn miner_apis(ctl: Arc<dyn MinerControl>) -> Vec<Api> {
    let api = |ns: &str, service: Service, public: bool| Api { namespace: ns.to_string(), version: "1.0".to_string(), service, public };
    vec![
        api("eth", PublicEthereumApi(ctl.clone()).service(), true),
        api("eth", PublicMinerApi(ctl.clone()).service(), true),
        api("miner", PrivateMinerApi(ctl).service(), false),
    ]
}
