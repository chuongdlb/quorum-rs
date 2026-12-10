//! Port of `consensus/ethash/sealer.go`: local sealing (mining threads) and the remote sealer
//! (work packages for external miners, HTTP notifications, submitted solutions and hashrates).

use super::*;
use crate::sentinel_error;
use crate::ChainHeaderReader;
use quorum_common::math::num_bigint::BigInt;
use quorum_common::math::u256_to_bigint;
use quorum_common::{hexutil, Hash, U256};
use quorum_types::{encode_nonce, BlockNonce, Block};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::AtomicU64;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::Instant;

/// staleThreshold is the maximum depth of the acceptable stale but valid ethash solution.
const STALE_THRESHOLD: u64 = 7;

sentinel_error!(pub ERR_NO_MINING_WORK, "no mining work available yet");
sentinel_error!(pub ERR_INVALID_SEAL_RESULT, "invalid or stale proof-of-work solution");

/// This is the timeout for HTTP requests to notify external miners.
const REMOTE_SEALER_TIMEOUT: Duration = Duration::from_secs(1);

/// Events of the `Seal` waiter (`select` over stop, locals and update).
pub(crate) enum SealEvent {
    Stop,
    Found(Arc<Block>),
    Update,
}

static SEAL_IDS: AtomicU64 = AtomicU64::new(1);

/// A seeded source of nonce seeds (Go `rand.New(rand.NewSource(crypto seed))`).
pub(crate) struct NonceRng(u64);

impl NonceRng {
    fn new() -> Result<NonceRng, Error> {
        let mut b = [0u8; 8];
        getrandom::getrandom(&mut b).map_err(|e| Error::msg(e.to_string()))?;
        Ok(NonceRng(u64::from_le_bytes(b)))
    }

    /// `Int63`: splitmix64
    fn int63(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        (z ^ (z >> 31)) >> 1
    }
}

impl Ethash {
    /// Seal implements consensus.Engine, attempting to find a nonce that satisfies the
    /// block's difficulty requirements. `chain`, `results` and `stop` may be absent (Go
    /// callers pass nil in tests: a nil results channel is never ready, a nil stop never
    /// fires).
    pub fn seal_inner(
        &self,
        chain: Option<Arc<dyn ChainHeaderReader>>,
        block: Arc<Block>,
        results: Option<Sender<Arc<Block>>>,
        stop: Option<Signal>,
    ) -> Result<(), Error> {
        // If we're running a fake PoW, simply return a 0 nonce immediately
        if self.config.pow_mode == Mode::Fake || self.config.pow_mode == Mode::FullFake {
            let mut header = block.header();
            header.nonce = BlockNonce::default();
            header.mix_digest = Hash::ZERO;
            let sent = results.as_ref().map(|r| r.send(Arc::new(block.with_seal(&header))).is_ok()).unwrap_or(false);
            if !sent {
                log::warn("Sealing result is not read by miner", &[("mode", "fake".into()), ("sealhash", self.seal_hash_of(&block.header()).to_hex())]);
            }
            return Ok(());
        }
        // If we're running a shared PoW, delegate sealing to it
        if let Some(s) = &self.shared {
            return s.seal_inner(chain, block, results, stop);
        }
        // Create a runner and the multiple search threads it directs
        let abort = Signal::new();

        let mut threads;
        {
            let g = self.lock.lock().unwrap();
            threads = *g;
            let mut rng = self.rng.lock().unwrap();
            if rng.is_none() {
                *rng = Some(NonceRng::new()?);
            }
        }
        if threads == 0 {
            threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as i64;
        }
        if threads < 0 {
            threads = 0; // Allows disabling local mining without extra logic around local/remote
        }
        // Push new work to remote sealer
        if let Some(r) = &self.remote {
            r.push_work(block.clone(), results.clone());
        }
        let me = self.me.upgrade().expect("engine alive");
        let (ev_tx, ev_rx) = channel::<SealEvent>();
        let mut miners: Vec<JoinHandle<()>> = Vec::new();
        for i in 0..threads {
            let nonce = self.rng.lock().unwrap().as_mut().expect("rng seeded").int63();
            let (me, block, abort, ev_tx) = (me.clone(), block.clone(), abort.clone(), ev_tx.clone());
            miners.push(std::thread::spawn(move || me.mine(&block, i as usize, nonce, &abort, &ev_tx)));
        }
        // Wait until sealing is terminated or a nonce is found
        let id = SEAL_IDS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.update.lock().unwrap().push((id, ev_tx.clone()));
        if let Some(stop) = &stop {
            let tx = ev_tx.clone();
            stop.subscribe(move || {
                let _ = tx.send(SealEvent::Stop);
            });
        }
        drop(ev_tx);
        std::thread::spawn(move || {
            match ev_rx.recv() {
                // Outside abort, stop all miner threads
                Ok(SealEvent::Stop) | Err(_) => abort.close(),
                // One of the threads found a block, abort all others
                Ok(SealEvent::Found(result)) => {
                    let sent = results.as_ref().map(|r| r.send(result).is_ok()).unwrap_or(false);
                    if !sent {
                        log::warn("Sealing result is not read by miner", &[("mode", "local".into()), ("sealhash", me.seal_hash_of(&block.header()).to_hex())]);
                    }
                    abort.close();
                }
                // Thread count was changed on user request, restart
                Ok(SealEvent::Update) => {
                    abort.close();
                    if let Err(e) = me.seal_inner(chain, block.clone(), results, stop) {
                        log::error("Failed to restart sealing after update", &[("err", e.to_string())]);
                    }
                }
            }
            me.update.lock().unwrap().retain(|(i, _)| *i != id);
            // Wait for all miners to terminate and return the block
            for m in miners {
                let _ = m.join();
            }
        });
        Ok(())
    }

    /// mine is the actual proof-of-work miner that searches for a nonce starting from seed
    /// that results in correct final block difficulty.
    fn mine(&self, block: &Block, id: usize, seed: u64, abort: &Signal, found: &Sender<SealEvent>) {
        // Extract some data from the header
        let header = block.header();
        let hash = self.seal_hash_of(&header);
        if header.difficulty.is_zero() {
            // Go panics dividing by zero
            log::error("Cannot mine a block with zero difficulty", &[("miner", id.to_string())]);
            return;
        }
        let target = (BigInt::from(1) << 256usize) / u256_to_bigint(header.difficulty);
        let target_u256 = quorum_common::math::bigint_to_u256(&target); // None: 2^256, every result qualifies
        let number = header.number.as_limbs()[0];
        let dataset = self.dataset(number, false);
        // Start generating random nonces until we abort or find a good one
        let mut attempts: i64 = 0;
        let mut nonce = seed;
        log::trace("Started ethash search for new nonces", &[("miner", id.to_string()), ("seed", seed.to_string())]);
        loop {
            if abort.is_closed() {
                // Mining terminated, update stats and abort
                log::trace("Ethash nonce search aborted", &[("miner", id.to_string()), ("attempts", nonce.wrapping_sub(seed).to_string())]);
                self.hashrate.mark(attempts);
                break;
            }
            // We don't have to update hash rate on every nonce, so update after after 2^X nonces
            attempts += 1;
            if attempts % (1 << 15) == 0 {
                self.hashrate.mark(attempts);
                attempts = 0;
            }
            // Compute the PoW value of this nonce
            let (digest, result) = hashimoto_full(dataset.words(), &hash.0, nonce);
            let ok = match target_u256 {
                Some(t) => U256::from_be_bytes(result) <= t,
                None => true,
            };
            if ok {
                // Correct nonce found, create a new header with it
                let mut header = header.clone();
                header.nonce = encode_nonce(nonce);
                header.mix_digest = Hash(digest);

                // Seal and return a block (if still needed)
                if !abort.is_closed() && found.send(SealEvent::Found(Arc::new(block.with_seal(&header)))).is_ok() {
                    log::trace("Ethash nonce found and reported", &[("miner", id.to_string()), ("attempts", nonce.wrapping_sub(seed).to_string()), ("nonce", nonce.to_string())]);
                } else {
                    log::trace("Ethash nonce found but discarded", &[("miner", id.to_string()), ("attempts", nonce.wrapping_sub(seed).to_string()), ("nonce", nonce.to_string())]);
                }
                break;
            }
            nonce = nonce.wrapping_add(1);
        }
    }
}

enum RemoteMsg {
    Work { block: Arc<Block>, results: Option<Sender<Arc<Block>>> },
    FetchWork(Sender<Result<[String; 4], Error>>),
    Submit { nonce: BlockNonce, mix_digest: Hash, hash: Hash, errc: Sender<Result<(), Error>> },
    SubmitRate { id: Hash, rate: u64, done: Sender<()> },
    FetchRate(Sender<u64>),
    Exit,
}

/// The handle of the remote sealer thread (Go `remoteSealer` channels).
pub(crate) struct RemoteSealer {
    tx: Sender<RemoteMsg>,
    request_exit: Signal,
    exit_ch: Signal,
}

impl RemoteSealer {
    pub(crate) fn exit_ch(&self) -> Signal {
        self.exit_ch.clone()
    }

    /// `close(requestExit); <-exitCh`
    pub(crate) fn close(&self) {
        self.request_exit.close();
        self.exit_ch.wait();
    }

    pub(crate) fn request_exit(&self) {
        self.request_exit.close();
    }

    pub(crate) fn push_work(&self, block: Arc<Block>, results: Option<Sender<Arc<Block>>>) {
        let _ = self.tx.send(RemoteMsg::Work { block, results });
    }

    pub(crate) fn fetch_rate(&self) -> Option<u64> {
        if self.exit_ch.is_closed() {
            return None;
        }
        let (tx, rx) = channel();
        self.tx.send(RemoteMsg::FetchRate(tx)).ok()?;
        rx.recv().ok()
    }

    /// API `GetWork`; `Err(None)` means the sealer stopped.
    pub(crate) fn fetch_work(&self) -> Result<[String; 4], Option<Error>> {
        if self.exit_ch.is_closed() {
            return Err(None);
        }
        let (tx, rx) = channel();
        self.tx.send(RemoteMsg::FetchWork(tx)).map_err(|_| None)?;
        match rx.recv() {
            Ok(Ok(w)) => Ok(w),
            Ok(Err(e)) => Err(Some(e)),
            Err(_) => Err(None),
        }
    }

    /// API `SubmitWork`
    pub(crate) fn submit_work(&self, nonce: BlockNonce, hash: Hash, digest: Hash) -> bool {
        if self.exit_ch.is_closed() {
            return false;
        }
        let (tx, rx) = channel();
        if self.tx.send(RemoteMsg::Submit { nonce, mix_digest: digest, hash, errc: tx }).is_err() {
            return false;
        }
        matches!(rx.recv(), Ok(Ok(())))
    }

    /// API `SubmitHashrate`
    pub(crate) fn submit_rate(&self, rate: u64, id: Hash) -> bool {
        if self.exit_ch.is_closed() {
            return false;
        }
        let (tx, rx) = channel();
        if self.tx.send(RemoteMsg::SubmitRate { id, rate, done: tx }).is_err() {
            return false;
        }
        // Block until hash rate submitted successfully.
        let _ = rx.recv();
        true
    }
}

pub(crate) fn start_remote_sealer(ethash: Weak<Ethash>, urls: Vec<String>, noverify: bool, notify_full: bool) -> RemoteSealer {
    let (tx, rx) = channel();
    let request_exit = Signal::new();
    let exit_ch = Signal::new();
    {
        let tx = tx.clone();
        request_exit.subscribe(move || {
            let _ = tx.send(RemoteMsg::Exit);
        });
    }
    let mut s = RemoteLoop { ethash, noverify, notify_urls: urls, notify_full, works: HashMap::new(), rates: HashMap::new(), current_block: None, current_work: Default::default(), results: None, notifiers: Vec::new() };
    let exit = exit_ch.clone();
    std::thread::spawn(move || {
        s.run(rx);
        // Go's deferred exit: cancel the notifications, wait for them, close(exitCh)
        for h in s.notifiers.drain(..) {
            let _ = h.join();
        }
        exit.close();
    });
    RemoteSealer { tx, request_exit, exit_ch }
}

struct Hashrate {
    ping: Instant,
    rate: u64,
}

struct RemoteLoop {
    ethash: Weak<Ethash>,
    noverify: bool,
    notify_urls: Vec<String>,
    notify_full: bool,
    works: HashMap<Hash, Arc<Block>>,
    rates: HashMap<Hash, Hashrate>,
    current_block: Option<Arc<Block>>,
    current_work: [String; 4],
    results: Option<Option<Sender<Arc<Block>>>>, // outer None: never assigned (Go nil channel)
    notifiers: Vec<JoinHandle<()>>,
}

impl RemoteLoop {
    fn run(&mut self, rx: Receiver<RemoteMsg>) {
        let tick = Duration::from_secs(5);
        let mut next_tick = Instant::now() + tick;
        loop {
            let wait = next_tick.saturating_duration_since(Instant::now());
            match rx.recv_timeout(wait) {
                Ok(RemoteMsg::Work { block, results }) => {
                    // Update current work with new received block. Note same work can be past
                    // twice, happens when changing CPU threads.
                    self.results = Some(results);
                    self.make_work(&block);
                    self.notify_work();
                }
                Ok(RemoteMsg::FetchWork(res)) => {
                    // Return current mining work to remote miner.
                    if self.current_block.is_none() {
                        let _ = res.send(Err(ERR_NO_MINING_WORK()));
                    } else {
                        let _ = res.send(Ok(self.current_work.clone()));
                    }
                }
                Ok(RemoteMsg::Submit { nonce, mix_digest, hash, errc }) => {
                    // Verify submitted PoW solution based on maintained mining blocks.
                    if self.submit_work(nonce, mix_digest, hash) {
                        let _ = errc.send(Ok(()));
                    } else {
                        let _ = errc.send(Err(ERR_INVALID_SEAL_RESULT()));
                    }
                }
                Ok(RemoteMsg::SubmitRate { id, rate, done }) => {
                    // Trace remote sealer's hash rate by submitted value.
                    self.rates.insert(id, Hashrate { rate, ping: Instant::now() });
                    let _ = done.send(());
                }
                Ok(RemoteMsg::FetchRate(req)) => {
                    // Gather all hash rate submitted by remote sealer.
                    let mut total: u64 = 0;
                    for r in self.rates.values() {
                        // this could overflow
                        total = total.wrapping_add(r.rate);
                    }
                    let _ = req.send(total);
                }
                Ok(RemoteMsg::Exit) | Err(RecvTimeoutError::Disconnected) => {
                    log::trace("Ethash remote sealer is exiting", &[]);
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {
                    next_tick = Instant::now() + tick;
                    // Clear stale submitted hash rate.
                    self.rates.retain(|_, r| r.ping.elapsed() <= Duration::from_secs(10));
                    // Clear stale pending blocks
                    if let Some(cur) = &self.current_block {
                        let cur_n = cur.number_u64();
                        self.works.retain(|_, b| b.number_u64() + STALE_THRESHOLD > cur_n);
                    }
                }
            }
        }
    }

    /// makeWork creates a work package for external miner.
    ///
    /// The work package consists of 3 strings:
    ///   result[0], 32 bytes hex encoded current block header pow-hash
    ///   result[1], 32 bytes hex encoded seed hash used for DAG
    ///   result[2], 32 bytes hex encoded boundary condition ("target"), 2^256/difficulty
    ///   result[3], hex encoded block number
    fn make_work(&mut self, block: &Arc<Block>) {
        let ethash = match self.ethash.upgrade() {
            Some(e) => e,
            None => return,
        };
        let hash = ethash.seal_hash_of(&block.header());
        self.current_work[0] = hash.to_hex();
        self.current_work[1] = Hash::from_slice(&seed_hash(block.number_u64())).to_hex();
        let target = (BigInt::from(1) << 256usize) / u256_to_bigint(block.difficulty());
        self.current_work[2] = Hash::from_slice(&target.to_bytes_be().1).to_hex();
        self.current_work[3] = hexutil::encode_big(&u256_to_bigint(block.number()));

        // Trace the seal work fetched by remote sealer.
        self.current_block = Some(block.clone());
        self.works.insert(hash, block.clone());
    }

    /// notifyWork notifies all the specified mining endpoints of the availability of new work
    /// to be processed.
    fn notify_work(&mut self) {
        let work = self.current_work.clone();

        // Encode the JSON payload of the notification. When NotifyFull is set, this is the
        // complete block header, otherwise it is a JSON array.
        let blob = if self.notify_full {
            serde_json::to_vec(&self.current_block.as_ref().expect("work set").header()).unwrap_or_default()
        } else {
            serde_json::to_vec(&work).unwrap_or_default()
        };
        self.notifiers.retain(|h| !h.is_finished());
        for url in &self.notify_urls {
            let (url, blob, work) = (url.clone(), blob.clone(), work.clone());
            self.notifiers.push(std::thread::spawn(move || send_notification(&url, &blob, &work)));
        }
    }

    /// submitWork verifies the submitted pow solution, returning whether the solution was
    /// accepted or not (not can be both a bad pow as well as any other error, like no pending
    /// work or stale mining result).
    fn submit_work(&mut self, nonce: BlockNonce, mix_digest: Hash, sealhash: Hash) -> bool {
        let ethash = match self.ethash.upgrade() {
            Some(e) => e,
            None => return false,
        };
        let current = match &self.current_block {
            None => {
                log::error("Pending work without block", &[("sealhash", sealhash.to_hex())]);
                return false;
            }
            Some(c) => c.clone(),
        };
        // Make sure the work submitted is present
        let block = match self.works.get(&sealhash) {
            None => {
                log::warn("Work submitted but none pending", &[("sealhash", sealhash.to_hex()), ("curnumber", current.number_u64().to_string())]);
                return false;
            }
            Some(b) => b.clone(),
        };
        // Verify the correctness of submitted result.
        let mut header = block.header();
        header.nonce = nonce;
        header.mix_digest = mix_digest;

        let start = Instant::now();
        if !self.noverify {
            if let Err(e) = ethash.verify_seal(None, &header, true) {
                log::warn("Invalid proof-of-work submitted", &[("sealhash", sealhash.to_hex()), ("elapsed", format!("{:?}", start.elapsed())), ("err", e.to_string())]);
                return false;
            }
        }
        // Make sure the result channel is assigned.
        let results = match &self.results {
            Some(Some(r)) => r.clone(),
            _ => {
                log::warn("Ethash result channel is empty, submitted mining result is rejected", &[]);
                return false;
            }
        };
        log::trace("Verified correct proof-of-work", &[("sealhash", sealhash.to_hex()), ("elapsed", format!("{:?}", start.elapsed()))]);

        // Solutions seems to be valid, return to the miner and notify acceptance.
        let solution = Arc::new(block.with_seal(&header));

        // The submitted solution is within the scope of acceptance.
        if solution.number_u64() + STALE_THRESHOLD > current.number_u64() {
            let (n, h) = (solution.number_u64(), solution.hash());
            if results.send(solution).is_ok() {
                log::debug("Work submitted is acceptable", &[("number", n.to_string()), ("sealhash", sealhash.to_hex()), ("hash", h.to_hex())]);
                return true;
            }
            log::warn("Sealing result is not read by miner", &[("mode", "remote".into()), ("sealhash", sealhash.to_hex())]);
            return false;
        }
        // The submitted block is too old to accept, drop it.
        log::warn("Work submitted is too old", &[("number", solution.number_u64().to_string()), ("sealhash", sealhash.to_hex()), ("hash", solution.hash().to_hex())]);
        false
    }
}

/// `sendNotification`: POSTs the JSON work package to an external miner (plain `http://` only;
/// the request has a 1 second budget like Go's `remoteSealerTimeout`).
fn send_notification(url: &str, json: &[u8], work: &[String; 4]) {
    let start = Instant::now();
    match post_json(url, json, start) {
        Err(e) => log::warn("Failed to notify remote miner", &[("err", e)]),
        Ok(()) => log::trace("Notified remote miner", &[("miner", url.to_string()), ("hash", work[0].clone()), ("target", work[2].clone())]),
    }
}

fn post_json(url: &str, body: &[u8], start: Instant) -> Result<(), String> {
    use std::net::ToSocketAddrs;
    let rest = url.strip_prefix("http://").ok_or_else(|| format!("unsupported protocol scheme in {url:?}"))?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let host_port = if authority.contains(':') { authority.to_string() } else { format!("{authority}:80") };
    let left = || REMOTE_SEALER_TIMEOUT.saturating_sub(start.elapsed()).max(Duration::from_millis(1));
    let addr = host_port.to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("no address")?;
    let mut s = std::net::TcpStream::connect_timeout(&addr, left()).map_err(|e| e.to_string())?;
    s.set_write_timeout(Some(left())).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(left())).map_err(|e| e.to_string())?;
    let req = format!("POST {path} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    s.write_all(req.as_bytes()).and_then(|_| s.write_all(body)).map_err(|e| e.to_string())?;
    // Wait for the response headers (Go's `Do` returns once they arrived)
    let mut buf = [0u8; 1024];
    let mut got = Vec::new();
    while !got.windows(4).any(|w| w == b"\r\n\r\n") {
        s.set_read_timeout(Some(left())).map_err(|e| e.to_string())?;
        let n = s.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
    }
    Ok(())
}

