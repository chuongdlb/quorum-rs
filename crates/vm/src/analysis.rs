//! Port of `core/vm/analysis.go`: JUMPDEST analysis.

/// A bit vector which maps bytes in a program. An unset bit means the byte is an opcode,
/// a set bit means it's data (i.e. argument of PUSHxx).
pub type BitVec = Vec<u8>;

#[inline]
fn set(bits: &mut [u8], pos: u64) {
    bits[(pos / 8) as usize] |= 0x80 >> (pos % 8);
}

#[inline]
fn set8(bits: &mut [u8], pos: u64) {
    bits[(pos / 8) as usize] |= 0xFFu8 >> (pos % 8);
    bits[(pos / 8) as usize + 1] |= !(0xFFu8 >> (pos % 8));
}

/// codeSegment checks if the position is in a code segment.
#[inline]
pub fn code_segment(bits: &[u8], pos: u64) -> bool {
    (bits[(pos / 8) as usize] & (0x80 >> (pos % 8))) == 0
}

/// codeBitmap collects data locations in code.
pub fn code_bitmap(code: &[u8]) -> BitVec {
    // The bitmap is 4 bytes longer than necessary, in case the code
    // ends with a PUSH32, the algorithm will push zeroes onto the
    // bitvector outside the bounds of the actual code.
    let mut bits = vec![0u8; code.len() / 8 + 1 + 4];
    let mut pc = 0u64;
    while pc < code.len() as u64 {
        let op = code[pc as usize];
        if (0x60..=0x7f).contains(&op) {
            let mut numbits = op - 0x60 + 1;
            pc += 1;
            while numbits >= 8 {
                set8(&mut bits, pc); // 8
                pc += 8;
                numbits -= 8;
            }
            while numbits > 0 {
                set(&mut bits, pc);
                pc += 1;
                numbits -= 1;
            }
        } else {
            pc += 1;
        }
    }
    bits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_data_not_code() {
        // PUSH1 0x5b (JUMPDEST byte as data)
        let code = [0x60u8, 0x5b, 0x5b];
        let bm = code_bitmap(&code);
        assert!(code_segment(&bm, 0));
        assert!(!code_segment(&bm, 1));
        assert!(code_segment(&bm, 2));
    }
}
