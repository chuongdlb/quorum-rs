//! Port of `core/chain_makers.go`.

use crate::block_validator::calc_gas_limit;
use crate::blockchain::BlockChain;
use crate::evm::ChainContext;
use crate::gaspool::GasPool;
use crate::state_processor::apply_transaction;
use quorum_common::{Address, Hash, U256};
use quorum_consensus::{misc, ChainHeaderReader, ChainReader, Engine};
use quorum_ethdb::Database;
use quorum_params::{dao_fork_block_extra, dao_fork_extra_range, ChainConfig, TEST_CHAIN_CONFIG};
use quorum_state::{StateDatabase, StateDb};
use quorum_types::{Block, BlockNonce, Header, Receipt, Transaction};
use quorum_vm::Config as VmConfig;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

/// BlockGen creates blocks for testing. See GenerateChain for a detailed explanation.
pub struct BlockGen {
    i: usize,
    parent: Arc<Block>,
    chain: Vec<Arc<Block>>,
    pub header: Header,
    pub statedb: Rc<StateDb>,

    gas_pool: Option<GasPool>,
    txs: Vec<Arc<Transaction>>,
    receipts: Vec<Receipt>,
    uncles: Vec<Header>,

    config: Arc<ChainConfig>,
    engine: Arc<dyn Engine>,

    /// Quorum
    private_statedb: Option<Rc<StateDb>>,
}

impl BlockGen {
    /// SetCoinbase sets the coinbase of the generated block. It can be called at most once.
    pub fn set_coinbase(&mut self, addr: Address) {
        if self.gas_pool.is_some() {
            if !self.txs.is_empty() {
                panic!("coinbase must be set before adding transactions");
            }
            panic!("coinbase can only be set once");
        }
        self.header.coinbase = addr;
        let mut gp = GasPool::default();
        gp.add_gas(self.header.gas_limit);
        self.gas_pool = Some(gp);
    }

    /// SetExtra sets the extra data field of the generated block.
    pub fn set_extra(&mut self, data: Vec<u8>) {
        self.header.extra = data;
    }

    /// SetNonce sets the nonce field of the generated block.
    pub fn set_nonce(&mut self, nonce: BlockNonce) {
        self.header.nonce = nonce;
    }

    /// SetDifficulty sets the difficulty field of the generated block. This method is useful for
    /// Clique tests where the difficulty does not depend on time. For the ethash tests, please
    /// use OffsetTime, which implicitly recalculates the diff.
    pub fn set_difficulty(&mut self, diff: U256) {
        self.header.difficulty = diff;
    }

    /// AddTx adds a transaction to the generated block. If no coinbase has been set, the block's
    /// coinbase is set to the zero address.
    ///
    /// AddTx panics if the transaction cannot be executed. In addition to the protocol-imposed
    /// limitations (gas limit, etc.), there are some further limitations on the content of
    /// transactions that can be added. Notably, contract code relying on the BLOCKHASH
    /// instruction will panic during execution.
    pub fn add_tx(&mut self, tx: Arc<Transaction>) {
        self.add_tx_with_chain_opt(None, tx);
    }

    /// AddTxWithChain adds a transaction to the generated block. If no coinbase has been set, the
    /// block's coinbase is set to the zero address.
    ///
    /// AddTxWithChain panics if the transaction cannot be executed. In addition to the
    /// protocol-imposed limitations (gas limit, etc.), there are some further limitations on the
    /// content of transactions that can be added. If contract code relies on the BLOCKHASH
    /// instruction, the block in chain will be returned.
    pub fn add_tx_with_chain(&mut self, bc: &Arc<BlockChain>, tx: Arc<Transaction>) {
        let ctx: Arc<dyn ChainContext> = bc.clone();
        self.add_tx_with_chain_opt(Some(ctx), tx);
    }

    fn add_tx_with_chain_opt(&mut self, bc: Option<Arc<dyn ChainContext>>, tx: Arc<Transaction>) {
        if self.gas_pool.is_none() {
            self.set_coinbase(Address::ZERO);
        }
        self.statedb.prepare(tx.hash(), Hash::ZERO, self.txs.len());
        // Quorum
        let private_db = match &self.private_statedb {
            None => self.statedb.clone(),
            Some(p) => {
                p.prepare(tx.hash(), Hash::ZERO, self.txs.len());
                p.clone()
            }
        };
        // End Quorum

        let used_gas = Rc::new(Cell::new(self.header.gas_used));
        let r = apply_transaction(
            &self.config,
            bc.as_ref(),
            Some(&self.header.coinbase.clone()),
            self.gas_pool.as_mut().unwrap(),
            &self.statedb,
            &private_db,
            &self.header,
            &tx,
            &used_gas,
            &VmConfig::default(),
            false,
            None,
            false,
        );
        self.header.gas_used = used_gas.get();
        let (receipt, _) = match r {
            Ok(r) => r,
            Err(e) => panic!("{}", e),
        };
        self.txs.push(tx);
        self.receipts.push(receipt);
    }

    /// The receipts of the transactions added so far (tests).
    pub fn receipts(&self) -> &[Receipt] {
        &self.receipts
    }

    /// GetBalance returns the balance of the given address at the generated block.
    pub fn get_balance(&self, addr: &Address) -> U256 {
        self.statedb.get_balance(addr)
    }

    /// AddUncheckedTx forcefully adds a transaction to the block without any validation.
    ///
    /// AddUncheckedTx will cause consensus failures when used during real chain processing. This
    /// is best used in conjunction with raw block insertion.
    pub fn add_unchecked_tx(&mut self, tx: Arc<Transaction>) {
        self.txs.push(tx);
    }

    /// Number returns the block number of the block being generated.
    pub fn number(&self) -> U256 {
        self.header.number
    }

    /// AddUncheckedReceipt forcefully adds a receipts to the block without a backing
    /// transaction.
    ///
    /// AddUncheckedReceipt will cause consensus failures when used during real chain processing.
    /// This is best used in conjunction with raw block insertion.
    pub fn add_unchecked_receipt(&mut self, receipt: Receipt) {
        self.receipts.push(receipt);
    }

    /// TxNonce returns the next valid transaction nonce for the account at addr. It panics if
    /// the account does not exist.
    pub fn tx_nonce(&self, addr: &Address) -> u64 {
        if !self.statedb.exist(addr) {
            panic!("account does not exist");
        }
        self.statedb.get_nonce(addr)
    }

    /// AddUncle adds an uncle header to the generated block.
    pub fn add_uncle(&mut self, h: Header) {
        self.uncles.push(h);
    }

    /// PrevBlock returns a previously generated block by number. It panics if num is greater or
    /// equal to the number of the block being generated. For index -1, PrevBlock returns the
    /// parent block given to GenerateChain.
    pub fn prev_block(&self, index: isize) -> Arc<Block> {
        if index >= self.i as isize {
            panic!("block index {} out of range ({},{})", index, -1, self.i);
        }
        if index == -1 {
            return self.parent.clone();
        }
        self.chain[index as usize].clone()
    }

    /// OffsetTime modifies the time instance of a block, implicitly changing its associated
    /// difficulty. It's useful to test scenarios where forking is not tied to chain length
    /// directly.
    pub fn offset_time(&mut self, seconds: i64) {
        self.header.time = self.header.time.wrapping_add(seconds as u64);
        if self.header.time <= self.parent.header_ref().time {
            panic!("block time out of range");
        }
        let chainreader = FakeChainReader { config: self.config.clone() };
        self.header.difficulty = self.engine.calc_difficulty(&chainreader, self.header.time, self.parent.header_ref());
    }

    /// The block the generator is working on (for tests).
    pub fn statedb(&self) -> &Rc<StateDb> {
        &self.statedb
    }
}

/// GenerateChain creates a chain of n blocks. The first block's parent will be the provided
/// parent. db is used to store intermediate states and should contain the parent's state trie.
///
/// The generator function is called with a new block generator for every block. Any
/// transactions and uncles added to the generator become part of the block. If gen is nil, the
/// blocks will be empty and their coinbase will be the zero address.
///
/// Blocks created by GenerateChain do not contain valid proof of work values. Inserting them
/// into BlockChain requires use of FakePow or a similar non-validating proof of work
/// implementation.
pub fn generate_chain(
    config: Option<Arc<ChainConfig>>,
    parent: &Arc<Block>,
    engine: &Arc<dyn Engine>,
    db: &Arc<dyn Database>,
    n: usize,
    mut gen: Option<&mut dyn FnMut(usize, &mut BlockGen)>,
) -> (Vec<Arc<Block>>, Vec<Vec<Receipt>>) {
    let config = config.unwrap_or_else(|| Arc::new(TEST_CHAIN_CONFIG.clone()));
    let mut blocks: Vec<Arc<Block>> = Vec::with_capacity(n);
    let mut receipts: Vec<Vec<Receipt>> = Vec::with_capacity(n);
    let chainreader = FakeChainReader { config: config.clone() };
    let mut parent = parent.clone();
    for i in 0..n {
        let statedb = Rc::new(StateDb::new(parent.root(), StateDatabase::new(db.clone())).unwrap_or_else(|e| panic!("{}", e)));
        // Quorum
        let private_statedb = Rc::new(StateDb::new(parent.root(), StateDatabase::new(db.clone())).unwrap_or_else(|e| panic!("{}", e)));
        let mut b = BlockGen {
            i,
            chain: blocks.clone(),
            parent: parent.clone(),
            statedb: statedb.clone(),
            private_statedb: Some(private_statedb),
            config: config.clone(),
            engine: engine.clone(),
            header: Header::default(),
            gas_pool: None,
            txs: Vec::new(),
            receipts: Vec::new(),
            uncles: Vec::new(),
        };
        b.header = make_header(&chainreader, &parent, &statedb, &b.engine);

        // Mutate the state and block according to any hard-fork specs
        if let Some(dao_block) = config.dao_fork_block {
            let limit = dao_block.wrapping_add(dao_fork_extra_range());
            if b.header.number >= dao_block && b.header.number < limit && config.dao_fork_support {
                b.header.extra = dao_fork_block_extra();
            }
        }
        if config.dao_fork_support && config.dao_fork_block == Some(b.header.number) {
            misc::apply_dao_hard_fork(&statedb);
        }
        // Execute any user modifications to the block
        if let Some(g) = gen.as_mut() {
            g(i, &mut b);
        }
        // Finalize and seal the block
        let mut header = b.header.clone();
        let block = b.engine.finalize_and_assemble(&chainreader, &mut header, &statedb, &b.txs, &b.uncles, &b.receipts).unwrap_or_else(|e| panic!("{}", e));
        // Write state changes to db
        let root = statedb.commit(config.is_eip158(&b.header.number)).unwrap_or_else(|e| panic!("state write error: {}", e));
        if let Err(e) = statedb.database().trie_db().commit(root, false, None) {
            panic!("trie write error: {}", e);
        }
        let block = Arc::new(block);
        blocks.push(block.clone());
        receipts.push(b.receipts);
        parent = block;
    }
    (blocks, receipts)
}

fn make_header(chain: &dyn ChainHeaderReader, parent: &Arc<Block>, state: &StateDb, engine: &Arc<dyn Engine>) -> Header {
    let time = if parent.time() == 0 { 10 } else { parent.time() + 10 }; // block time is fixed at 10 seconds

    Header {
        root: state.intermediate_root(chain.config().is_eip158(&parent.number())),
        parent_hash: parent.hash(),
        coinbase: parent.coinbase(),
        difficulty: engine.calc_difficulty(
            chain,
            time,
            &Header { number: parent.number(), time: time - 10, difficulty: parent.difficulty(), uncle_hash: parent.uncle_hash(), ..Default::default() },
        ),
        gas_limit: calc_gas_limit(parent, parent.gas_limit(), parent.gas_limit(), parent.gas_limit()),
        number: parent.number().wrapping_add(U256::from(1u64)),
        time,
        ..Default::default()
    }
}

/// makeHeaderChain creates a deterministic chain of headers rooted at parent.
pub fn make_header_chain(parent: &Header, n: usize, engine: &Arc<dyn Engine>, db: &Arc<dyn Database>, seed: u8) -> Vec<Arc<Header>> {
    let blocks = make_block_chain(&Arc::new(Block::new_with_header(parent)), n, engine, db, seed);
    blocks.iter().map(|b| Arc::new(b.header())).collect()
}

/// makeBlockChain creates a deterministic chain of blocks rooted at parent.
pub fn make_block_chain(parent: &Arc<Block>, n: usize, engine: &Arc<dyn Engine>, db: &Arc<dyn Database>, seed: u8) -> Vec<Arc<Block>> {
    let mut gen = |i: usize, b: &mut BlockGen| {
        let mut a = [0u8; 20];
        a[0] = seed;
        a[19] = i as u8;
        b.set_coinbase(Address::from(a));
    };
    let (blocks, _) = generate_chain(Some(Arc::new(TEST_CHAIN_CONFIG.clone())), parent, engine, db, n, Some(&mut gen));
    blocks
}

/// `fakeChainReader`
pub struct FakeChainReader {
    pub config: Arc<ChainConfig>,
}

impl ChainHeaderReader for FakeChainReader {
    /// Config returns the chain configuration.
    fn config(&self) -> &ChainConfig {
        &self.config
    }
    fn current_header(&self) -> Arc<Header> {
        // Go returns nil here; nothing the engines call during generation reads it.
        Arc::new(Header::default())
    }
    fn get_header_by_number(&self, _number: u64) -> Option<Arc<Header>> {
        None
    }
    fn get_header_by_hash(&self, _hash: &Hash) -> Option<Arc<Header>> {
        None
    }
    fn get_header(&self, _hash: &Hash, _number: u64) -> Option<Arc<Header>> {
        None
    }
}

impl ChainReader for FakeChainReader {
    fn get_block(&self, _hash: &Hash, _number: u64) -> Option<Arc<Block>> {
        None
    }
}
