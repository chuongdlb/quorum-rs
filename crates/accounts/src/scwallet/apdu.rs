//! Port of `accounts/scwallet/apdu.go`.

/// Go `commandAPDU`: a command to send to the smartcard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandApdu {
    pub cla: u8,
    pub ins: u8,
    pub p1: u8,
    pub p2: u8,
    pub data: Vec<u8>,
    pub le: u8,
}

impl CommandApdu {
    /// Go `serialize`: `Cla Ins P1 P2 [Lc Data] Le`. Like Go's `uint8(len(Data))`, a data
    /// length above 255 wraps.
    pub fn serialize(&self) -> Vec<u8> {
        let mut buf = vec![self.cla, self.ins, self.p1, self.p2];
        if !self.data.is_empty() {
            buf.push(self.data.len() as u8);
            buf.extend_from_slice(&self.data);
        }
        buf.push(self.le);
        buf
    }
}

/// Go `responseAPDU`: a response from the smartcard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResponseApdu {
    pub data: Vec<u8>,
    pub sw1: u8,
    pub sw2: u8,
}

impl ResponseApdu {
    /// Go `deserialize`.
    pub fn deserialize(data: &[u8]) -> Result<ResponseApdu, String> {
        if data.len() < 2 {
            return Err(format!("can not deserialize data: payload too short ({} < 2)", data.len()));
        }
        let n = data.len() - 2;
        Ok(ResponseApdu { data: data[..n].to_vec(), sw1: data[n], sw2: data[n + 1] })
    }
}
