//! Port of `accounts/usbwallet/trezor`: the subset of the Trezor protobuf messages the wallet
//! driver exchanges, written with prost derives (proto2 optional fields, unpacked repeated).
//! Field numbers and the `MessageType` ids come from `messages*.proto`.

use prost::Message;

/// A Trezor wire message with its `MessageType` id (Go `trezor.Type`).
pub trait TrezorMessage: Message + Default {
    const KIND: u16;
}

macro_rules! kind {
    ($t:ty, $n:expr) => {
        impl TrezorMessage for $t {
            const KIND: u16 = $n;
        }
    };
}

#[derive(Clone, PartialEq, Message)]
pub struct Initialize {
    #[prost(bytes = "vec", optional, tag = "1")]
    pub state: Option<Vec<u8>>,
    #[prost(bool, optional, tag = "2")]
    pub skip_passphrase: Option<bool>,
}
kind!(Initialize, 0);

#[derive(Clone, PartialEq, Message)]
pub struct Features {
    #[prost(string, optional, tag = "1")]
    pub vendor: Option<String>,
    #[prost(uint32, optional, tag = "2")]
    pub major_version: Option<u32>,
    #[prost(uint32, optional, tag = "3")]
    pub minor_version: Option<u32>,
    #[prost(uint32, optional, tag = "4")]
    pub patch_version: Option<u32>,
    #[prost(string, optional, tag = "10")]
    pub label: Option<String>,
}
kind!(Features, 17);

#[derive(Clone, PartialEq, Message)]
pub struct Ping {
    #[prost(string, optional, tag = "1")]
    pub message: Option<String>,
    #[prost(bool, optional, tag = "2")]
    pub button_protection: Option<bool>,
    #[prost(bool, optional, tag = "3")]
    pub pin_protection: Option<bool>,
    #[prost(bool, optional, tag = "4")]
    pub passphrase_protection: Option<bool>,
}
kind!(Ping, 1);

#[derive(Clone, PartialEq, Message)]
pub struct Success {
    #[prost(string, optional, tag = "1")]
    pub message: Option<String>,
}
kind!(Success, 2);

#[derive(Clone, PartialEq, Message)]
pub struct Failure {
    #[prost(int32, optional, tag = "1")]
    pub code: Option<i32>,
    #[prost(string, optional, tag = "2")]
    pub message: Option<String>,
}
kind!(Failure, 3);

#[derive(Clone, PartialEq, Message)]
pub struct PinMatrixRequest {
    #[prost(int32, optional, tag = "1")]
    pub r#type: Option<i32>,
}
kind!(PinMatrixRequest, 18);

#[derive(Clone, PartialEq, Message)]
pub struct PinMatrixAck {
    #[prost(string, optional, tag = "1")]
    pub pin: Option<String>,
}
kind!(PinMatrixAck, 19);

#[derive(Clone, PartialEq, Message)]
pub struct ButtonRequest {
    #[prost(int32, optional, tag = "1")]
    pub code: Option<i32>,
    #[prost(string, optional, tag = "2")]
    pub data: Option<String>,
}
kind!(ButtonRequest, 26);

#[derive(Clone, PartialEq, Message)]
pub struct ButtonAck {}
kind!(ButtonAck, 27);

#[derive(Clone, PartialEq, Message)]
pub struct PassphraseRequest {
    #[prost(bool, optional, tag = "1")]
    pub on_device: Option<bool>,
}
kind!(PassphraseRequest, 41);

#[derive(Clone, PartialEq, Message)]
pub struct PassphraseAck {
    #[prost(string, optional, tag = "1")]
    pub passphrase: Option<String>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub state: Option<Vec<u8>>,
}
kind!(PassphraseAck, 42);

#[derive(Clone, PartialEq, Message)]
pub struct EthereumGetAddress {
    #[prost(uint32, repeated, packed = "false", tag = "1")]
    pub address_n: Vec<u32>,
    #[prost(bool, optional, tag = "2")]
    pub show_display: Option<bool>,
}
kind!(EthereumGetAddress, 56);

#[derive(Clone, PartialEq, Message)]
pub struct EthereumAddress {
    #[prost(bytes = "vec", optional, tag = "1")]
    pub address_bin: Option<Vec<u8>>,
    #[prost(string, optional, tag = "2")]
    pub address_hex: Option<String>,
}
kind!(EthereumAddress, 57);

#[derive(Clone, PartialEq, Message)]
pub struct EthereumSignTx {
    #[prost(uint32, repeated, packed = "false", tag = "1")]
    pub address_n: Vec<u32>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub nonce: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "3")]
    pub gas_price: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "4")]
    pub gas_limit: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "5")]
    pub to_bin: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "6")]
    pub value: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "7")]
    pub data_initial_chunk: Option<Vec<u8>>,
    #[prost(uint32, optional, tag = "8")]
    pub data_length: Option<u32>,
    #[prost(uint32, optional, tag = "9")]
    pub chain_id: Option<u32>,
    #[prost(uint32, optional, tag = "10")]
    pub tx_type: Option<u32>,
    #[prost(string, optional, tag = "11")]
    pub to_hex: Option<String>,
}
kind!(EthereumSignTx, 58);

#[derive(Clone, PartialEq, Message)]
pub struct EthereumTxRequest {
    #[prost(uint32, optional, tag = "1")]
    pub data_length: Option<u32>,
    #[prost(uint32, optional, tag = "2")]
    pub signature_v: Option<u32>,
    #[prost(bytes = "vec", optional, tag = "3")]
    pub signature_r: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "4")]
    pub signature_s: Option<Vec<u8>>,
}
kind!(EthereumTxRequest, 59);

#[derive(Clone, PartialEq, Message)]
pub struct EthereumTxAck {
    #[prost(bytes = "vec", optional, tag = "1")]
    pub data_chunk: Option<Vec<u8>>,
}
kind!(EthereumTxAck, 60);

/// `MessageType_Failure` and `MessageType_ButtonRequest`.
pub const MESSAGE_TYPE_FAILURE: u16 = 3;
pub const MESSAGE_TYPE_BUTTON_REQUEST: u16 = 26;

/// Go `trezor.Name`: the textual name of a message type ("" when unknown).
pub fn name(kind: u16) -> &'static str {
    MESSAGE_TYPE_NAMES.iter().find(|(k, _)| *k == kind).map(|(_, n)| *n).unwrap_or("")
}

/// Go `MessageType_name` (without the `MessageType_` prefix).
pub(crate) const MESSAGE_TYPE_NAMES: &[(u16, &str)] = &[
    (0, "Initialize"),
    (1, "Ping"),
    (2, "Success"),
    (3, "Failure"),
    (4, "ChangePin"),
    (5, "WipeDevice"),
    (9, "GetEntropy"),
    (10, "Entropy"),
    (13, "LoadDevice"),
    (14, "ResetDevice"),
    (17, "Features"),
    (18, "PinMatrixRequest"),
    (19, "PinMatrixAck"),
    (20, "Cancel"),
    (24, "ClearSession"),
    (25, "ApplySettings"),
    (26, "ButtonRequest"),
    (27, "ButtonAck"),
    (28, "ApplyFlags"),
    (34, "BackupDevice"),
    (35, "EntropyRequest"),
    (36, "EntropyAck"),
    (41, "PassphraseRequest"),
    (42, "PassphraseAck"),
    (77, "PassphraseStateRequest"),
    (78, "PassphraseStateAck"),
    (45, "RecoveryDevice"),
    (46, "WordRequest"),
    (47, "WordAck"),
    (55, "GetFeatures"),
    (63, "SetU2FCounter"),
    (6, "FirmwareErase"),
    (7, "FirmwareUpload"),
    (8, "FirmwareRequest"),
    (32, "SelfTest"),
    (11, "GetPublicKey"),
    (12, "PublicKey"),
    (15, "SignTx"),
    (21, "TxRequest"),
    (22, "TxAck"),
    (29, "GetAddress"),
    (30, "Address"),
    (38, "SignMessage"),
    (39, "VerifyMessage"),
    (40, "MessageSignature"),
    (23, "CipherKeyValue"),
    (48, "CipheredKeyValue"),
    (53, "SignIdentity"),
    (54, "SignedIdentity"),
    (61, "GetECDHSessionKey"),
    (62, "ECDHSessionKey"),
    (71, "CosiCommit"),
    (72, "CosiCommitment"),
    (73, "CosiSign"),
    (74, "CosiSignature"),
    (100, "DebugLinkDecision"),
    (101, "DebugLinkGetState"),
    (102, "DebugLinkState"),
    (103, "DebugLinkStop"),
    (104, "DebugLinkLog"),
    (110, "DebugLinkMemoryRead"),
    (111, "DebugLinkMemory"),
    (112, "DebugLinkMemoryWrite"),
    (113, "DebugLinkFlashErase"),
    (450, "EthereumGetPublicKey"),
    (451, "EthereumPublicKey"),
    (56, "EthereumGetAddress"),
    (57, "EthereumAddress"),
    (58, "EthereumSignTx"),
    (59, "EthereumTxRequest"),
    (60, "EthereumTxAck"),
    (64, "EthereumSignMessage"),
    (65, "EthereumVerifyMessage"),
    (66, "EthereumMessageSignature"),
    (67, "NEMGetAddress"),
    (68, "NEMAddress"),
    (69, "NEMSignTx"),
    (70, "NEMSignedTx"),
    (75, "NEMDecryptMessage"),
    (76, "NEMDecryptedMessage"),
    (114, "LiskGetAddress"),
    (115, "LiskAddress"),
    (116, "LiskSignTx"),
    (117, "LiskSignedTx"),
    (118, "LiskSignMessage"),
    (119, "LiskMessageSignature"),
    (120, "LiskVerifyMessage"),
    (121, "LiskGetPublicKey"),
    (122, "LiskPublicKey"),
    (150, "TezosGetAddress"),
    (151, "TezosAddress"),
    (152, "TezosSignTx"),
    (153, "TezosSignedTx"),
    (154, "TezosGetPublicKey"),
    (155, "TezosPublicKey"),
    (202, "StellarSignTx"),
    (203, "StellarTxOpRequest"),
    (207, "StellarGetAddress"),
    (208, "StellarAddress"),
    (210, "StellarCreateAccountOp"),
    (211, "StellarPaymentOp"),
    (212, "StellarPathPaymentOp"),
    (213, "StellarManageOfferOp"),
    (214, "StellarCreatePassiveOfferOp"),
    (215, "StellarSetOptionsOp"),
    (216, "StellarChangeTrustOp"),
    (217, "StellarAllowTrustOp"),
    (218, "StellarAccountMergeOp"),
    (220, "StellarManageDataOp"),
    (221, "StellarBumpSequenceOp"),
    (230, "StellarSignedTx"),
    (250, "TronGetAddress"),
    (251, "TronAddress"),
    (252, "TronSignTx"),
    (253, "TronSignedTx"),
    (303, "CardanoSignTx"),
    (304, "CardanoTxRequest"),
    (305, "CardanoGetPublicKey"),
    (306, "CardanoPublicKey"),
    (307, "CardanoGetAddress"),
    (308, "CardanoAddress"),
    (309, "CardanoTxAck"),
    (310, "CardanoSignedTx"),
    (350, "OntologyGetAddress"),
    (351, "OntologyAddress"),
    (352, "OntologyGetPublicKey"),
    (353, "OntologyPublicKey"),
    (354, "OntologySignTransfer"),
    (355, "OntologySignedTransfer"),
    (356, "OntologySignWithdrawOng"),
    (357, "OntologySignedWithdrawOng"),
    (358, "OntologySignOntIdRegister"),
    (359, "OntologySignedOntIdRegister"),
    (360, "OntologySignOntIdAddAttributes"),
    (361, "OntologySignedOntIdAddAttributes"),
    (400, "RippleGetAddress"),
    (401, "RippleAddress"),
    (402, "RippleSignTx"),
    (403, "RippleSignedTx"),
    (501, "MoneroTransactionInitRequest"),
    (502, "MoneroTransactionInitAck"),
    (503, "MoneroTransactionSetInputRequest"),
    (504, "MoneroTransactionSetInputAck"),
    (505, "MoneroTransactionInputsPermutationRequest"),
    (506, "MoneroTransactionInputsPermutationAck"),
    (507, "MoneroTransactionInputViniRequest"),
    (508, "MoneroTransactionInputViniAck"),
    (509, "MoneroTransactionAllInputsSetRequest"),
    (510, "MoneroTransactionAllInputsSetAck"),
    (511, "MoneroTransactionSetOutputRequest"),
    (512, "MoneroTransactionSetOutputAck"),
    (513, "MoneroTransactionAllOutSetRequest"),
    (514, "MoneroTransactionAllOutSetAck"),
    (515, "MoneroTransactionSignInputRequest"),
    (516, "MoneroTransactionSignInputAck"),
    (517, "MoneroTransactionFinalRequest"),
    (518, "MoneroTransactionFinalAck"),
    (530, "MoneroKeyImageExportInitRequest"),
    (531, "MoneroKeyImageExportInitAck"),
    (532, "MoneroKeyImageSyncStepRequest"),
    (533, "MoneroKeyImageSyncStepAck"),
    (534, "MoneroKeyImageSyncFinalRequest"),
    (535, "MoneroKeyImageSyncFinalAck"),
    (540, "MoneroGetAddress"),
    (541, "MoneroAddress"),
    (542, "MoneroGetWatchKey"),
    (543, "MoneroWatchKey"),
    (546, "DebugMoneroDiagRequest"),
    (547, "DebugMoneroDiagAck"),
    (550, "MoneroGetTxKeyRequest"),
    (551, "MoneroGetTxKeyAck"),
    (552, "MoneroLiveRefreshStartRequest"),
    (553, "MoneroLiveRefreshStartAck"),
    (554, "MoneroLiveRefreshStepRequest"),
    (555, "MoneroLiveRefreshStepAck"),
    (556, "MoneroLiveRefreshFinalRequest"),
    (557, "MoneroLiveRefreshFinalAck"),
    (600, "EosGetPublicKey"),
    (601, "EosPublicKey"),
    (602, "EosSignTx"),
    (603, "EosTxActionRequest"),
    (604, "EosTxActionAck"),
    (605, "EosSignedTx"),
    (700, "BinanceGetAddress"),
    (701, "BinanceAddress"),
    (702, "BinanceGetPublicKey"),
    (703, "BinancePublicKey"),
    (704, "BinanceSignTx"),
    (705, "BinanceTxRequest"),
    (706, "BinanceTransferMsg"),
    (707, "BinanceOrderMsg"),
    (708, "BinanceCancelMsg"),
    (709, "BinanceSignedTx"),
];
