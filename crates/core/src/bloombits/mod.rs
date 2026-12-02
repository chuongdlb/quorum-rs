//! Port of `core/bloombits`: the bloom filter bit-vector generator and the pipelined matcher
//! used to filter logs by address and topic.

mod generator;
mod matcher;

pub use generator::{Error, Generator};
pub use matcher::{Matcher, MatcherSession, Retrieval};

#[cfg(test)]
mod generator_tests;
