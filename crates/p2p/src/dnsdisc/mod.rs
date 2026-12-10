//! Port of `p2p/dnsdisc`: node discovery via DNS (EIP-1459). It provides a [`Client`] that
//! syncs and iterates node trees published as DNS TXT records and a [`Tree`] type used to
//! build and sign such trees.

mod base32;
mod client;
mod dns;
mod error;
mod support;
mod sync;
mod tree;

pub use client::{Client, Config, RandomIterator, Resolver};
pub use dns::SystemResolver;
pub use error::Error;
pub use tree::{make_tree, parse_url, sort_by_id, Tree};

#[cfg(test)]
mod client_tests;
#[cfg(test)]
mod diff_tests;
#[cfg(test)]
mod sync_tests;
#[cfg(test)]
mod tree_tests;
