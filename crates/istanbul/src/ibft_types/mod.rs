//! Port of `consensus/istanbul/ibft/types` (package `ibfttypes`): the legacy IBFT message
//! envelope and the consensus state.

mod message;
mod state;

pub use message::*;
pub use state::*;
