//! Port of `core/chain_indexer_test.go`.

use super::*;
use quorum_ethdb::rawdb::new_table;
use quorum_common::U256;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};

fn rand_u64() -> u64 {
    use std::cell::Cell;
    thread_local! { static S: Cell<u64> = const { Cell::new(0x1234_5678_9abc_def1) }; }
    S.with(|s| {
        let mut x = s.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        s.set(x);
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    })
}

/// Runs multiple tests with randomized parameters.
#[test]
fn test_chain_indexer_single() {
    for _ in 0..10 {
        test_chain_indexer(1);
    }
}

/// Runs multiple tests with randomized parameters and different number of chain backends.
#[test]
fn test_chain_indexer_with_children() {
    for i in 2..8 {
        test_chain_indexer(i);
    }
}

/// The test side of `testChainIndexBackend`; the indexer owns a [`BackendHandle`] to the shared
/// counters.
struct TestChainIndexBackend {
    indexer: Option<Arc<ChainIndexer>>,
    section: AtomicU64,
    header_cnt: AtomicU64,
    stored: u64,
    process_rx: Receiver<u64>,
    shared: Arc<Shared>,
}

struct Shared {
    section: AtomicU64,
    header_cnt: AtomicU64,
    section_size: u64,
    process_tx: Mutex<Sender<u64>>,
}

struct BackendHandle(Arc<Shared>);

impl ChainIndexerBackend for BackendHandle {
    fn reset(&mut self, _ctx: &Context, section: u64, _prev_head: Hash) -> Result<(), String> {
        self.0.section.store(section, Ordering::SeqCst);
        self.0.header_cnt.store(0, Ordering::SeqCst);
        Ok(())
    }

    fn process(&mut self, _ctx: &Context, header: &Header) -> Result<(), String> {
        let n = self.0.header_cnt.fetch_add(1, Ordering::SeqCst) + 1;
        if n > self.0.section_size {
            panic!("Processing too many headers");
        }
        let _ = self.0.process_tx.lock().unwrap().send(header.number.as_limbs()[0]);
        Ok(())
    }

    fn commit(&mut self) -> Result<(), String> {
        if self.0.header_cnt.load(Ordering::SeqCst) != self.0.section_size {
            panic!("Not enough headers processed");
        }
        Ok(())
    }

    fn prune(&mut self, _threshold: u64) -> Result<(), String> {
        Ok(())
    }
}

impl TestChainIndexBackend {
    fn indexer(&self) -> &Arc<ChainIndexer> {
        self.indexer.as_ref().unwrap()
    }

    /// assertSections verifies if a chain indexer has the correct number of section.
    fn assert_sections(&self) {
        // Keep trying for 3 seconds if it does not match
        let mut sections = 0;
        for _ in 0..300 {
            sections = self.indexer().sections().0;
            if sections == self.stored {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("Canonical section count mismatch: have {}, want {}", sections, self.stored);
    }

    /// assertBlocks expects processing calls after new blocks have arrived. If the failNum <
    /// headNum then we are simulating a scenario where a reorg has happened after the
    /// processing has started and the processing of a section fails.
    fn assert_blocks(&mut self, head_num: u64, fail_num: u64) -> (u64, bool) {
        let (confirms_req, section_size) = (self.indexer().confirms_req, self.indexer().section_size);
        if head_num >= confirms_req {
            let mut sections = (head_num + 1 - confirms_req) / section_size;
            if sections > self.stored {
                // expect processed blocks
                let mut expectd = self.stored * section_size;
                while expectd < sections * section_size {
                    if expectd > fail_num {
                        // rolled back after processing started, no more process calls expected
                        // wait until updating is done to make sure that processing actually fails
                        let mut updating = false;
                        for _ in 0..300 {
                            {
                                let g = self.indexer().lock.lock().unwrap();
                                updating = g.known_sections > g.stored_sections;
                            }
                            if !updating {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        if updating {
                            panic!("update did not finish");
                        }
                        sections = expectd / section_size;
                        break;
                    }
                    match self.process_rx.recv_timeout(Duration::from_secs(10)) {
                        Err(_) => panic!("Expected processed block #{}, got nothing", expectd),
                        Ok(processed) => assert_eq!(processed, expectd, "Expected processed block #{expectd}, got #{processed}"),
                    }
                    expectd += 1;
                }
                self.stored = sections;
            }
        }
        if self.stored == 0 {
            return (0, false);
        }
        (self.stored * section_size - 1, true)
    }

    fn reorg(&mut self, head_num: u64) -> u64 {
        let section_size = self.indexer().section_size;
        let first_changed = (head_num + 1) / section_size;
        if first_changed < self.stored {
            self.stored = first_changed;
        }
        self.stored * section_size
    }
}

/// testChainIndexer runs a test with either a single chain indexer or a chain of multiple
/// backends. The section size and required confirmation count parameters are randomized.
fn test_chain_indexer(count: usize) {
    let db: Arc<dyn Database> = rawdb::new_memory_database();

    // Create a chain of indexers and ensure they all report empty
    let mut backends: Vec<TestChainIndexBackend> = Vec::new();
    for i in 0..count {
        let section_size = rand_u64() % 100 + 1;
        let confirms_req = rand_u64() % 10;
        let (tx, rx) = channel();
        let shared = Arc::new(Shared { section: AtomicU64::new(0), header_cnt: AtomicU64::new(0), section_size, process_tx: Mutex::new(tx) });
        let table: Arc<dyn Database> = Arc::new(new_table(db.clone(), std::str::from_utf8(&[i as u8]).unwrap()));
        let indexer = ChainIndexer::new(db.clone(), table, Box::new(BackendHandle(shared.clone())), section_size, confirms_req, Duration::ZERO, &format!("indexer-{i}"));
        backends.push(TestChainIndexBackend {
            indexer: Some(indexer.clone()),
            section: AtomicU64::new(0),
            header_cnt: AtomicU64::new(0),
            stored: 0,
            process_rx: rx,
            shared,
        });

        assert_eq!(indexer.sections().0, 0, "Canonical section count mismatch");
        if i > 0 {
            backends[i - 1].indexer().add_child_indexer(&indexer);
        }
    }
    struct CloseOnDrop(Arc<ChainIndexer>);
    impl Drop for CloseOnDrop {
        fn drop(&mut self) {
            let _ = self.0.close(); // parent indexer shuts down children
        }
    }
    let _closer = CloseOnDrop(backends[0].indexer().clone());

    // notify pings the root indexer about a new head or reorg, then expect processed blocks if
    // a section is processable
    let mut notify = |head_num: u64, fail_num: u64, reorg: bool| {
        let mut head_num = head_num;
        backends[0].indexer().new_head(head_num, reorg);
        if reorg {
            for backend in backends.iter_mut() {
                head_num = backend.reorg(head_num);
                backend.assert_sections();
            }
            return;
        }
        for backend in backends.iter_mut() {
            let (h, cascade) = backend.assert_blocks(head_num, fail_num);
            head_num = h;
            if !cascade {
                break;
            }
            backend.assert_sections();
        }
    };
    // inject inserts a new random canonical header into the database directly
    let inject = |number: u64| {
        let mut header = Header { number: U256::from(number), extra: (rand_u64() >> 1).to_be_bytes().iter().skip_while(|b| **b == 0).copied().collect(), ..Default::default() };
        if number > 0 {
            header.parent_hash = rawdb::read_canonical_hash(&*db, number - 1);
        }
        rawdb::write_header(&*db, &header);
        rawdb::write_canonical_hash(&*db, &header.hash(), number);
    };
    // Start indexer with an already existing chain
    for i in 0..=100 {
        inject(i);
    }
    notify(100, 100, false);

    // Add new blocks one by one
    for i in 101..=1000 {
        inject(i);
        notify(i, i, false);
    }
    // Do a reorg
    notify(500, 500, true);

    // Create new fork
    for i in 501..=1000 {
        inject(i);
        notify(i, i, false);
    }
    for i in 1001..=1500 {
        inject(i);
    }
    // Failed processing scenario where less blocks are available than notified
    notify(2000, 1500, false);

    // Notify about a reorg (which could have caused the missing blocks if happened during processing)
    notify(1500, 1500, true);

    // Create new fork
    for i in 1501..=2000 {
        inject(i);
        notify(i, i, false);
    }
    let _ = (&backends[0].section, &backends[0].header_cnt, &backends[0].shared.section);
}
