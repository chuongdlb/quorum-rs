//! Port of `consensus/istanbul/types.go`: `Proposal`, `Request`, `View`, `Preprepare`,
//! `Subject`.

use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

use crate::Typed;
use quorum_common::{Hash, U256};
use quorum_rlp::{encode_list, Decodable, Encodable, ListDecoder};
use quorum_types::Block;

/// Go's `Proposal` interface has exactly one implementor, `*types.Block` (the `var _ Proposal =
/// &types.Block{}` assertion; every `proposal.(*types.Block)` assertion in the tree succeeds,
/// and no test defines another implementation), so it is the block itself here.
pub type Proposal = Arc<Block>;

/// Go `Request`: a request for consensus on a proposal.
#[derive(Clone, Debug)]
pub struct Request {
    pub proposal: Proposal,
}

/// Go `View`: a round of a sequence (`Round` and `Sequence` are `*big.Int` that are never nil
/// in practice; values wider than 256 bits cannot be represented).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub round: U256,
    pub sequence: U256,
}

impl View {
    pub fn new(round: U256, sequence: U256) -> View {
        View { round, sequence }
    }

    /// Go `View.Cmp`: the sequence first, then the round.
    pub fn cmp(&self, y: &View) -> Ordering {
        match self.sequence.cmp(&y.sequence) {
            Ordering::Equal => self.round.cmp(&y.round),
            o => o,
        }
    }
}

impl fmt::Display for View {
    /// Go `View.String` (`Uint64()` keeps the low 64 bits).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{{Round: {}, Sequence: {}}}", self.round.as_limbs()[0], self.sequence.as_limbs()[0])
    }
}

impl Encodable for View {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.round.rlp_append(o);
            self.sequence.rlp_append(o);
        });
    }
}

impl Decodable for View {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf).typed("istanbul.View")?;
        let round: U256 = l.next().typed("istanbul.View")?;
        let sequence: U256 = l.next().typed("istanbul.View")?;
        l.finish()?;
        Ok(View { round, sequence })
    }
}

/// Go `Preprepare`.
#[derive(Clone, Debug)]
pub struct Preprepare {
    pub view: View,
    pub proposal: Proposal,
}

impl Encodable for Preprepare {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.view.rlp_append(o);
            self.proposal.rlp_append(o);
        });
    }
}

impl Decodable for Preprepare {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf).typed("istanbul.Preprepare")?;
        let view: View = l.next().typed("istanbul.Preprepare")?;
        let block: Block = l.next().typed("istanbul.Preprepare")?;
        l.finish()?;
        Ok(Preprepare { view, proposal: Arc::new(block) })
    }
}

/// Go `Subject`: the (view, digest) the PREPARE and COMMIT messages vote on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subject {
    pub view: View,
    pub digest: Hash,
}

impl fmt::Display for Subject {
    /// Go `Subject.String`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{{View: {}, Digest: {}}}", self.view, self.digest)
    }
}

impl Encodable for Subject {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.view.rlp_append(o);
            self.digest.rlp_append(o);
        });
    }
}

impl Decodable for Subject {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf).typed("istanbul.Subject")?;
        let view: View = l.next().typed("istanbul.Subject")?;
        let digest: Hash = l.next().typed("istanbul.Subject")?;
        l.finish()?;
        Ok(Subject { view, digest })
    }
}
