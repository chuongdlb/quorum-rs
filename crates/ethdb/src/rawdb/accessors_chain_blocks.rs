//! The block-typed part of `core/rawdb/accessors_chain.go` (plus `accessors_chain_quorum.go`):
//! the ancient-aware readers for canonical hashes, headers, bodies, total difficulty and
//! receipts, `ReadBlock`/`WriteBlock`, bad blocks and `FindCommonAncestor`.
//!
//! The block-type independent pieces (key-value-only readers, head pointers, deleters, the
//! hash/number iterators) live in `accessors_chain.rs`; the functions here take an
//! [`ethdb.Reader`](crate::Reader) so that they fall back to the freezer exactly like Go.
//!
//! Where Go returns `nil` this port returns `None`. Errors Go only logs are printed in the
//! Go log style on stderr (as in the rest of this crate).

use quorum_common::{Hash, U256};
use quorum_params::ChainConfig;
use quorum_rlp::{self as rlp, Decodable, Encodable};
use quorum_types::{derive_fields, Block, Body, Header, QuorumReceiptExtraData, Receipt, ReceiptForStorage};

use super::accessors_chain::{bytes_to_hash, read_head_block_hash, read_head_header_hash, read_header_number, write_header_number};
use super::crit;
use super::schema::*;
use crate::{AncientWriter, KeyValueReader, KeyValueWriter, Reader};

/// Go `badBlockToKeep`.
pub const BAD_BLOCK_TO_KEEP: usize = 10;

/// Go `Int.Uint64()` of a header/block number: the low 64 bits.
pub fn number_u64(n: &U256) -> u64 {
    n.as_limbs()[0]
}

fn ancient_or_empty(db: &dyn Reader, kind: &str, number: u64) -> Vec<u8> {
    db.ancient(kind, number).unwrap_or_default()
}

/// Go `ReadCanonicalHash`: the hash assigned to a canonical block number (freezer first).
pub fn read_canonical_hash(db: &dyn Reader, number: u64) -> Hash {
    let mut data = ancient_or_empty(db, FREEZER_HASH_TABLE, number);
    if data.is_empty() {
        data = db.get(&header_hash_key(number)).unwrap_or_default();
        // In the background the freezer is moving data from leveldb to flat files: retry the
        // ancient store if the key-value store no longer has it.
        if data.is_empty() {
            data = ancient_or_empty(db, FREEZER_HASH_TABLE, number);
        }
    }
    if data.is_empty() {
        return Hash::default();
    }
    bytes_to_hash(&data)
}

/// Go `decodeHeaderRLP` (`rlp.Decode` of a reader: trailing bytes are ignored).
fn decode_header_rlp(data: &[u8]) -> Option<Header> {
    let mut buf = data;
    match Header::rlp_decode(&mut buf) {
        Ok(h) => Some(h),
        Err(e) => {
            eprintln!("ERROR Invalid block header RLP err={e}");
            None
        }
    }
}

/// Go `readHeaderRLP` (Quorum variant that compares against the decoded header's hash):
/// `None` when nothing is stored, otherwise the raw RLP and its decoding (`None` when the
/// stored blob is not a valid header).
fn read_header_rlp_decoded(db: &dyn Reader, hash: &Hash, number: u64) -> Option<(Vec<u8>, Option<Header>)> {
    // First try the ancient database. Quorum: parse the header to compare using the right
    // hash (the IBFT hash is based on a filtered header).
    let data = ancient_or_empty(db, FREEZER_HEADER_TABLE, number);
    if !data.is_empty() {
        if let Some(header) = decode_header_rlp(&data) {
            if header.hash() == *hash {
                return Some((data, Some(header)));
            }
        }
    }
    // Then try the key-value store.
    let data = db.get(&header_key(number, hash)).unwrap_or_default();
    if !data.is_empty() {
        let header = decode_header_rlp(&data);
        return Some((data, header));
    }
    // The freezer may have moved the data between the two checks.
    let data = ancient_or_empty(db, FREEZER_HEADER_TABLE, number);
    if !data.is_empty() {
        if let Some(header) = decode_header_rlp(&data) {
            if header.hash() == *hash {
                return Some((data, Some(header)));
            }
        }
    }
    None
}

/// Go `ReadHeaderRLP`: a block header in its raw RLP database encoding (empty if absent).
pub fn read_header_rlp(db: &dyn Reader, hash: &Hash, number: u64) -> Vec<u8> {
    read_header_rlp_decoded(db, hash, number).map(|(d, _)| d).unwrap_or_default()
}

/// Go `HasHeader`: verifies the existence of a block header corresponding to the hash.
pub fn has_header(db: &dyn Reader, hash: &Hash, number: u64) -> bool {
    if let Ok(has) = db.ancient(FREEZER_HASH_TABLE, number) {
        if bytes_to_hash(&has) == *hash {
            return true;
        }
    }
    matches!(db.has(&header_key(number, hash)), Ok(true))
}

/// Go `ReadHeader`: the block header corresponding to the hash.
pub fn read_header(db: &dyn Reader, hash: &Hash, number: u64) -> Option<Header> {
    let (_, header) = read_header_rlp_decoded(db, hash, number)?;
    if header.is_none() {
        eprintln!("ERROR Invalid block header RLP hash={hash}");
    }
    header
}

/// Go `WriteHeader`: stores a block header and the hash-to-number mapping.
pub fn write_header(db: &dyn KeyValueWriter, header: &Header) {
    let hash = header.hash();
    let number = number_u64(&header.number);
    // Write the hash -> number mapping
    write_header_number(db, &hash, number);
    // Write the encoded header
    let data = rlp::encode(header);
    if let Err(e) = db.put(&header_key(number, &hash), &data) {
        crit("Failed to store header", &e);
    }
}

/// Go `ReadBodyRLP`: the block body (transactions and uncles) in RLP encoding.
pub fn read_body_rlp(db: &dyn Reader, hash: &Hash, number: u64) -> Vec<u8> {
    read_ancient_checked(db, FREEZER_BODIES_TABLE, &block_body_key(number, hash), hash, number)
}

/// The lookup shared by `ReadBodyRLP`, `ReadTdRLP` and `ReadReceiptsRLP`: ancient (with a
/// hash comparison, since the freezer only keeps canonical data), then the key-value store,
/// then the ancient store again.
fn read_ancient_checked(db: &dyn Reader, table: &str, key: &[u8], hash: &Hash, number: u64) -> Vec<u8> {
    let ancient_matches = |db: &dyn Reader| -> Option<Vec<u8>> {
        let data = ancient_or_empty(db, table, number);
        if !data.is_empty() {
            let h = ancient_or_empty(db, FREEZER_HASH_TABLE, number);
            if bytes_to_hash(&h) == *hash {
                return Some(data);
            }
        }
        None
    };
    if let Some(d) = ancient_matches(db) {
        return d;
    }
    let data = db.get(key).unwrap_or_default();
    if !data.is_empty() {
        return data;
    }
    ancient_matches(db).unwrap_or_default()
}

/// Go `ReadCanonicalBodyRLP`: the body of the canonical block at `number`, in RLP encoding.
pub fn read_canonical_body_rlp(db: &dyn Reader, number: u64) -> Vec<u8> {
    // If it's an ancient one, we don't need the canonical hash
    let mut data = ancient_or_empty(db, FREEZER_BODIES_TABLE, number);
    if data.is_empty() {
        // Need to get the hash
        data = db.get(&block_body_key(number, &read_canonical_hash(db, number))).unwrap_or_default();
        if data.is_empty() {
            data = ancient_or_empty(db, FREEZER_BODIES_TABLE, number);
        }
    }
    data
}

/// Go `WriteBodyRLP`.
pub fn write_body_rlp(db: &dyn KeyValueWriter, hash: &Hash, number: u64, rlp: &[u8]) {
    if let Err(e) = db.put(&block_body_key(number, hash), rlp) {
        crit("Failed to store block body", &e);
    }
}

/// Go `HasBody`: verifies the existence of a block body corresponding to the hash.
pub fn has_body(db: &dyn Reader, hash: &Hash, number: u64) -> bool {
    if let Ok(has) = db.ancient(FREEZER_HASH_TABLE, number) {
        if bytes_to_hash(&has) == *hash {
            return true;
        }
    }
    matches!(db.has(&block_body_key(number, hash)), Ok(true))
}

/// Go `ReadBody`: the block body corresponding to the hash.
pub fn read_body(db: &dyn Reader, hash: &Hash, number: u64) -> Option<Body> {
    let data = read_body_rlp(db, hash, number);
    if data.is_empty() {
        return None;
    }
    let mut buf = &data[..];
    match Body::rlp_decode(&mut buf) {
        Ok(b) => Some(b),
        Err(e) => {
            eprintln!("ERROR Invalid block body RLP hash={hash} err={e}");
            None
        }
    }
}

/// Go `WriteBody`: stores a block body into the database.
pub fn write_body(db: &dyn KeyValueWriter, hash: &Hash, number: u64, body: &Body) {
    write_body_rlp(db, hash, number, &rlp::encode(body));
}

/// Go `ReadTdRLP`: a block's total difficulty in RLP encoding.
pub fn read_td_rlp(db: &dyn Reader, hash: &Hash, number: u64) -> Vec<u8> {
    read_ancient_checked(db, FREEZER_DIFFICULTY_TABLE, &header_td_key(number, hash), hash, number)
}

/// Go `ReadTd`: a block's total difficulty (`*big.Int`, limited here to 256 bits).
pub fn read_td(db: &dyn Reader, hash: &Hash, number: u64) -> Option<U256> {
    let data = read_td_rlp(db, hash, number);
    if data.is_empty() {
        return None;
    }
    let mut buf = &data[..];
    match U256::rlp_decode(&mut buf) {
        Ok(td) => Some(td),
        Err(e) => {
            eprintln!("ERROR Invalid block total difficulty RLP hash={hash} err={e}");
            None
        }
    }
}

/// Go `WriteTd`.
pub fn write_td(db: &dyn KeyValueWriter, hash: &Hash, number: u64, td: &U256) {
    if let Err(e) = db.put(&header_td_key(number, hash), &rlp::encode(td)) {
        crit("Failed to store block total difficulty", &e);
    }
}

/// Go `HasReceipts`: verifies the existence of all the transaction receipts of a block.
pub fn has_receipts(db: &dyn Reader, hash: &Hash, number: u64) -> bool {
    if let Ok(has) = db.ancient(FREEZER_HASH_TABLE, number) {
        if bytes_to_hash(&has) == *hash {
            return true;
        }
    }
    matches!(db.has(&block_receipts_key(number, hash)), Ok(true))
}

/// Go `ReadReceiptsRLP`: all the transaction receipts of a block in RLP encoding.
pub fn read_receipts_rlp(db: &dyn Reader, hash: &Hash, number: u64) -> Vec<u8> {
    read_ancient_checked(db, FREEZER_RECEIPT_TABLE, &block_receipts_key(number, hash), hash, number)
}

/// Go `ReadRawReceipts`: all the receipts of a block. The receipt metadata fields are not
/// guaranteed to be populated; use [`read_receipts`] if the metadata is needed.
///
/// The stored value is the standard receipt list optionally followed by the Quorum extra
/// data list (private-state receipts per PSI and revert reasons).
pub fn read_raw_receipts(db: &dyn Reader, hash: &Hash, number: u64) -> Option<Vec<Receipt>> {
    let data = read_receipts_rlp(db, hash, number);
    if data.is_empty() {
        return None;
    }
    let invalid = |e: rlp::Error| {
        eprintln!("ERROR Invalid receipt array RLP hash={hash} err={e}");
    };
    // split the data into the standard receipt rlp list and the quorum extraData bytes
    let extra_data = match rlp::split_list(&data) {
        Ok((_, rest)) => rest,
        Err(e) => {
            invalid(e);
            return None;
        }
    };
    // `SplitList` does not include the list header in its content: re-slice the original
    let vanilla = &data[..data.len() - extra_data.len()];
    // Convert the receipts from their storage form to their internal representation
    let storage = match decode_vec_exact::<ReceiptForStorage>(vanilla) {
        Ok(v) => v,
        Err(e) => {
            invalid(e);
            return None;
        }
    };
    let mut receipts: Vec<Receipt> = storage.into_iter().map(|r| r.0).collect();
    if !extra_data.is_empty() {
        let extras = match decode_vec_exact::<QuorumReceiptExtraData>(extra_data) {
            Ok(v) => v,
            Err(e) => {
                invalid(e);
                return None;
            }
        };
        for (i, extra) in extras.iter().enumerate() {
            match receipts.get_mut(i) {
                Some(r) => r.fill_receipt_extra_data_from_storage(Some(extra)),
                None => {
                    // Go indexes out of range (panics) on such a corrupt value
                    eprintln!("ERROR Invalid receipt array RLP hash={hash} err=extra data without receipt");
                    return None;
                }
            }
        }
    }
    Some(receipts)
}

/// Go `ReadReceipts`: all the receipts of a block including their metadata fields, derived
/// from the block body (so a missing body yields `None` even if the receipts are stored).
pub fn read_receipts(db: &dyn Reader, hash: &Hash, number: u64, config: &ChainConfig) -> Option<Vec<Receipt>> {
    // We're deriving many fields from the block body, retrieve beside the receipt
    let mut receipts = read_raw_receipts(db, hash, number)?;
    let Some(body) = read_body(db, hash, number) else {
        eprintln!("ERROR Missing body but have receipt hash={hash} number={number}");
        return None;
    };
    if let Err(e) = derive_fields(&mut receipts, config, *hash, number, &body.transactions) {
        eprintln!("ERROR Failed to derive block receipts fields hash={hash} number={number} err={e}");
        return None;
    }
    Some(receipts)
}

fn encode_storage_receipts(receipts: &[Receipt]) -> Vec<u8> {
    let mut out = Vec::new();
    rlp::encode_list(&mut out, |o| receipts.iter().for_each(|r| r.encode_for_storage(o)));
    out
}

/// The Quorum extra data of a receipt (Go's embedded `QuorumReceiptExtraData`).
fn extra_data_of(r: &Receipt) -> QuorumReceiptExtraData {
    QuorumReceiptExtraData { ps_receipts: r.ps_receipts.clone(), revert_reason: r.revert_reason.clone() }
}

/// Go `WriteReceipts`: stores all the transaction receipts of a block. The Quorum extra data
/// list is appended to the standard list (as one value) only when some receipt has any.
pub fn write_receipts(db: &dyn KeyValueWriter, hash: &Hash, number: u64, receipts: &[Receipt]) {
    // Convert the receipts into their storage form and serialize them
    let mut bytes = encode_storage_receipts(receipts);
    if receipts.iter().any(|r| !extra_data_of_is_empty(r)) {
        let extras: Vec<QuorumReceiptExtraData> = receipts.iter().map(extra_data_of).collect();
        rlp::encode_list(&mut bytes, |o| extras.iter().for_each(|e| e.encode_rlp(o)));
    }
    // Store the flattened receipt slice
    if let Err(e) = db.put(&block_receipts_key(number, hash), &bytes) {
        crit("Failed to store block receipts", &e);
    }
}

/// Go `QuorumReceiptExtraData.IsEmpty` without building the struct.
fn extra_data_of_is_empty(r: &Receipt) -> bool {
    r.ps_receipts.as_ref().map_or(true, |m| m.is_empty()) && r.revert_reason.is_none()
}

/// Go `ReadBlock`: an entire block assembled from the stored header and body.
pub fn read_block(db: &dyn Reader, hash: &Hash, number: u64) -> Option<Block> {
    let header = read_header(db, hash, number)?;
    let body = read_body(db, hash, number)?;
    Some(Block::new_with_header(&header).with_body(&body.transactions, &body.uncles))
}

/// Go `WriteBlock`: serializes a block into the database, header and body separately.
pub fn write_block(db: &dyn KeyValueWriter, block: &Block) {
    write_body(db, &block.hash(), block.number_u64(), &block.body());
    write_header(db, block.header_ref());
}

/// Go `WriteAncientBlock`: writes the entire block data into the ancient store and returns
/// the total written size.
pub fn write_ancient_block(db: &dyn AncientWriter, block: &Block, receipts: &[Receipt], td: &U256) -> usize {
    // Encode all block components to RLP format.
    let header_blob = rlp::encode(block.header_ref());
    let body_blob = rlp::encode(&block.body());
    let receipt_blob = encode_storage_receipts(receipts);
    let td_blob = rlp::encode(td);
    let hash = block.hash();
    // Write all blobs to the flat files.
    if let Err(e) = db.append_ancient(block.number_u64(), hash.as_bytes(), &header_blob, &body_blob, &receipt_blob, &td_blob) {
        crit("Failed to write block data to ancient store", &e);
    }
    header_blob.len() + body_blob.len() + receipt_blob.len() + td_blob.len() + 32
}

/// Go `badBlock`.
struct BadBlock {
    header: Header,
    body: Body,
}

impl Encodable for BadBlock {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        rlp::encode_list(out, |o| {
            self.header.rlp_append(o);
            self.body.rlp_append(o);
        });
    }
}

impl Decodable for BadBlock {
    fn rlp_decode(buf: &mut &[u8]) -> rlp::Result<Self> {
        let mut l = rlp::ListDecoder::new(buf)?;
        let header = l.next()?;
        let body = l.next()?;
        l.finish()?;
        Ok(BadBlock { header, body })
    }
}

/// Go `rlp.DecodeBytes` into a slice: the whole input must be consumed.
fn decode_vec_exact<T: Decodable>(blob: &[u8]) -> rlp::Result<Vec<T>> {
    let mut buf = blob;
    let v = rlp::decode_vec::<T>(&mut buf)?;
    if !buf.is_empty() {
        return Err(rlp::Error::MoreThanOneValue);
    }
    Ok(v)
}

fn bad_block_to_block(bad: &BadBlock) -> Block {
    Block::new_with_header(&bad.header).with_body(&bad.body.transactions, &bad.body.uncles)
}

/// Go `ReadBadBlock`: the bad block with the corresponding block hash.
pub fn read_bad_block(db: &dyn Reader, hash: &Hash) -> Option<Block> {
    let blob = db.get(BAD_BLOCK_KEY).ok()?;
    let bad_blocks = decode_vec_exact::<BadBlock>(&blob).ok()?;
    bad_blocks.iter().find(|bad| bad.header.hash() == *hash).map(bad_block_to_block)
}

/// Go `ReadAllBadBlocks`: all the bad blocks in the database, sorted in reverse order by
/// number. Empty where Go returns `nil`.
pub fn read_all_bad_blocks(db: &dyn Reader) -> Vec<Block> {
    let Ok(blob) = db.get(BAD_BLOCK_KEY) else { return Vec::new() };
    match decode_vec_exact::<BadBlock>(&blob) {
        Ok(v) => v.iter().map(bad_block_to_block).collect(),
        Err(_) => Vec::new(),
    }
}

/// Go `WriteBadBlock`: serializes the bad block into the database. If the cumulated bad
/// blocks exceed the limitation, the oldest are dropped.
pub fn write_bad_block<D: KeyValueReader + KeyValueWriter + ?Sized>(db: &D, block: &Block) {
    let blob = match db.get(BAD_BLOCK_KEY) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("WARN  Failed to load old bad blocks error={e}");
            Vec::new()
        }
    };
    let mut bad_blocks: Vec<BadBlock> = Vec::new();
    if !blob.is_empty() {
        match decode_vec_exact::<BadBlock>(&blob) {
            Ok(v) => bad_blocks = v,
            Err(e) => crit("Failed to decode old bad blocks", &crate::Error::other(e.to_string())),
        }
    }
    for b in &bad_blocks {
        if number_u64(&b.header.number) == block.number_u64() && b.header.hash() == block.hash() {
            eprintln!("INFO  Skip duplicated bad block number={} hash={}", block.number_u64(), block.hash());
            return;
        }
    }
    bad_blocks.push(BadBlock { header: block.header(), body: block.body() });
    // sort.Sort(sort.Reverse(badBlocks)): descending by number. Go's sort is not stable but
    // is an insertion sort (hence stable) for the <= 12 elements handled here.
    bad_blocks.sort_by(|a, b| number_u64(&b.header.number).cmp(&number_u64(&a.header.number)));
    bad_blocks.truncate(BAD_BLOCK_TO_KEEP);
    let mut data = Vec::new();
    rlp::encode_list(&mut data, |o| bad_blocks.iter().for_each(|b| b.rlp_append(o)));
    if let Err(e) = db.put(BAD_BLOCK_KEY, &data) {
        crit("Failed to write bad blocks", &e);
    }
}

/// Go `DeleteBadBlocks`: deletes all the bad blocks from the database.
pub fn delete_bad_blocks(db: &dyn KeyValueWriter) {
    if let Err(e) = db.delete(BAD_BLOCK_KEY) {
        crit("Failed to delete bad blocks", &e);
    }
}

/// Go `HasBadBlock` (`accessors_chain_quorum.go`): whether the block with the hash is a bad
/// block. dep: Istanbul
pub fn has_bad_block(db: &dyn Reader, hash: &Hash) -> bool {
    read_bad_block(db, hash).is_some()
}

/// Go `FindCommonAncestor`: the last common ancestor of two block headers.
pub fn find_common_ancestor(db: &dyn Reader, a: &Header, b: &Header) -> Option<Header> {
    let mut a = a.clone();
    let mut b = b.clone();
    let bn = number_u64(&b.number);
    while number_u64(&a.number) > bn {
        a = read_header(db, &a.parent_hash, number_u64(&a.number).wrapping_sub(1))?;
    }
    let an = number_u64(&a.number);
    while an < number_u64(&b.number) {
        b = read_header(db, &b.parent_hash, number_u64(&b.number).wrapping_sub(1))?;
    }
    while a.hash() != b.hash() {
        a = read_header(db, &a.parent_hash, number_u64(&a.number).wrapping_sub(1))?;
        b = read_header(db, &b.parent_hash, number_u64(&b.number).wrapping_sub(1))?;
    }
    Some(a)
}

/// Go `ReadHeadHeader`: the current canonical head header.
pub fn read_head_header(db: &dyn Reader) -> Option<Header> {
    let head_header_hash = read_head_header_hash(db);
    if head_header_hash == Hash::default() {
        return None;
    }
    let head_header_number = read_header_number(db, &head_header_hash)?;
    read_header(db, &head_header_hash, head_header_number)
}

/// Go `ReadHeadBlock`: the current canonical head block.
pub fn read_head_block(db: &dyn Reader) -> Option<Block> {
    let head_block_hash = read_head_block_hash(db);
    if head_block_hash == Hash::default() {
        return None;
    }
    let head_block_number = read_header_number(db, &head_block_hash)?;
    read_block(db, &head_block_hash, head_block_number)
}
