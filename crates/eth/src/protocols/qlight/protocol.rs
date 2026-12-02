//! Port of `eth/protocols/qlight/protocol.go`.

use quorum_qlight::BlockPrivateData;
use quorum_rlp::{decode_vec, encode_list, Decodable, Encodable, RlpDecodable, RlpEncodable};

/// Go `QLightStatusMsg`.
pub const QLIGHT_STATUS_MSG: u64 = 0x11;
/// Go `QLightTokenUpdateMsg`.
pub const QLIGHT_TOKEN_UPDATE_MSG: u64 = 0x12;
/// Go `QLightNewBlockPrivateDataMsg`.
pub const QLIGHT_NEW_BLOCK_PRIVATE_DATA_MSG: u64 = 0x13;

/// Go `QLightProtocolLength`: the number of message codes of the protocol.
pub const QLIGHT_PROTOCOL_LENGTH: u64 = 20;

/// Go `QLIGHT65`.
pub const QLIGHT65: u32 = 65;

/// Go `ProtocolName`.
pub const PROTOCOL_NAME: &str = "qlight";

/// Go `maxMessageSize`.
pub const MAX_MESSAGE_SIZE: u32 = 10 * 1024 * 1024;

pub const ERR_NO_STATUS_MSG: &str = "no status message";
pub const ERR_MSG_TOO_LARGE: &str = "message too long";
pub const ERR_DECODE: &str = "invalid message";
pub const ERR_INVALID_MSG_CODE: &str = "invalid message code";

/// Go `qLightStatusData`: the qlight handshake message.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "qlight.qLightStatusData")]
pub struct QLightStatusData {
    #[rlp(go_name = "ProtocolVersion")]
    pub protocol_version: u32,
    #[rlp(go_name = "Server")]
    pub server: bool,
    #[rlp(go_name = "PSI")]
    pub psi: String,
    #[rlp(go_name = "Token")]
    pub token: String,
}

/// Go `qLightTokenUpdateData`: the token update message.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "qlight.qLightTokenUpdateData")]
pub struct QLightTokenUpdateData {
    #[rlp(go_name = "Token")]
    pub token: String,
}

/// Go `BlockPrivateDataPacket`: the private data of a number of blocks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockPrivateDataPacket(pub Vec<BlockPrivateData>);

impl Encodable for BlockPrivateDataPacket {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| self.0.iter().for_each(|b| b.rlp_append(o)))
    }
}

impl Decodable for BlockPrivateDataPacket {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        Ok(BlockPrivateDataPacket(decode_vec::<BlockPrivateData>(buf)?))
    }
}

impl BlockPrivateDataPacket {
    /// Go `Name`.
    pub fn name(&self) -> &'static str {
        "BlockPrivateData"
    }

    /// Go `Kind`.
    pub fn kind(&self) -> u64 {
        QLIGHT_NEW_BLOCK_PRIVATE_DATA_MSG
    }
}
