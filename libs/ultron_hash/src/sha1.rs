//! RFC 3174 SHA-1 digest, used for RFC 6455 WebSocket handshake keys.

const BLOCK_LEN: usize = 64;
const LENGTH_FIELD_OFFSET: usize = 56;

const INITIAL_STATE: [u32; 5] = [
    0x6745_2301,
    0xefcd_ab89,
    0x98ba_dcfe,
    0x1032_5476,
    0xc3d2_e1f0,
];

/// Incremental SHA-1 hasher.
#[derive(Debug, Clone)]
pub struct Sha1 {
    state: [u32; 5],
    buffer: [u8; BLOCK_LEN],
    buffer_len: usize,
    total_bits: u64,
}

impl Default for Sha1 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha1 {
    pub const fn new() -> Self {
        Self {
            state: INITIAL_STATE,
            buffer: [0u8; BLOCK_LEN],
            buffer_len: 0,
            total_bits: 0,
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        let mut remaining = data;

        if self.buffer_len > 0 {
            let needed = BLOCK_LEN - self.buffer_len;
            let take = remaining.len().min(needed);
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&remaining[..take]);
            self.buffer_len += take;
            remaining = &remaining[take..];

            if self.buffer_len == BLOCK_LEN {
                let block = self.buffer;
                compress(&mut self.state, &block);
                self.buffer_len = 0;
            }
        }

        while remaining.len() >= BLOCK_LEN {
            let mut block = [0u8; BLOCK_LEN];
            block.copy_from_slice(&remaining[..BLOCK_LEN]);
            compress(&mut self.state, &block);
            remaining = &remaining[BLOCK_LEN..];
        }

        if !remaining.is_empty() {
            self.buffer[..remaining.len()].copy_from_slice(remaining);
            self.buffer_len = remaining.len();
        }
    }

    pub fn chain_update(mut self, data: &[u8]) -> Self {
        self.update(data);
        self
    }

    pub fn finalize(mut self) -> [u8; 20] {
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;

        if self.buffer_len > LENGTH_FIELD_OFFSET {
            self.buffer[self.buffer_len..].fill(0);
            let block = self.buffer;
            compress(&mut self.state, &block);
            self.buffer.fill(0);
        } else {
            self.buffer[self.buffer_len..LENGTH_FIELD_OFFSET].fill(0);
        }

        self.buffer[LENGTH_FIELD_OFFSET..].copy_from_slice(&self.total_bits.to_be_bytes());
        let final_block = self.buffer;
        compress(&mut self.state, &final_block);

        let mut digest = [0u8; 20];
        for (index, word) in self.state.iter().enumerate() {
            let start = index * 4;
            digest[start..start + 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }
}

fn expand_schedule(block: &[u8; BLOCK_LEN]) -> [u32; 80] {
    let mut schedule = [0u32; 80];

    for index in 0..16 {
        let offset = index * 4;
        schedule[index] = u32::from_be_bytes([
            block[offset],
            block[offset + 1],
            block[offset + 2],
            block[offset + 3],
        ]);
    }

    for index in 16..80 {
        let combined = schedule[index - 3]
            ^ schedule[index - 8]
            ^ schedule[index - 14]
            ^ schedule[index - 16];
        schedule[index] = combined.rotate_left(1);
    }

    schedule
}

fn compress(state: &mut [u32; 5], block: &[u8; BLOCK_LEN]) {
    let schedule = expand_schedule(block);
    let mut reg_a = state[0];
    let mut reg_b = state[1];
    let mut reg_c = state[2];
    let mut reg_d = state[3];
    let mut reg_e = state[4];

    for round in 0..80 {
        let (mixed, constant) = match round {
            0..=19 => ((reg_b & reg_c) | ((!reg_b) & reg_d), 0x5a82_7999u32),
            20..=39 => (reg_b ^ reg_c ^ reg_d, 0x6ed9_eba1u32),
            40..=59 => ((reg_b & reg_c) | (reg_b & reg_d) | (reg_c & reg_d), 0x8f1b_bcdc),
            _ => (reg_b ^ reg_c ^ reg_d, 0xca62_c1d6u32),
        };

        let next_a = reg_a
            .rotate_left(5)
            .wrapping_add(mixed)
            .wrapping_add(reg_e)
            .wrapping_add(constant)
            .wrapping_add(schedule[round]);

        reg_e = reg_d;
        reg_d = reg_c;
        reg_c = reg_b.rotate_left(30);
        reg_b = reg_a;
        reg_a = next_a;
    }

    let delta = [reg_a, reg_b, reg_c, reg_d, reg_e];
    for (slot, addend) in state.iter_mut().zip(delta) {
        *slot = slot.wrapping_add(addend);
    }
}

/// Computes the 20-byte SHA-1 digest of `data`.
pub fn sha1(data: impl AsRef<[u8]>) -> [u8; 20] {
    Sha1::new().chain_update(data.as_ref()).finalize()
}

/// Computes the 40-character lowercase hex SHA-1 digest of `data`.
pub fn sha1_hex(data: impl AsRef<[u8]>) -> String {
    crate::hex::encode(&sha1(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_rfc_3174_and_rfc_6455_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex("abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_hex("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        // RFC 6455 section 1.3 WebSocket Sec-WebSocket-Accept example.
        assert_eq!(
            sha1_hex("dGhlIHNhbXBsZSBub25jZQ==258EAFA5-E914-47DA-95CA-C5AB0DC85B11"),
            "b37a4f2cc0624f1690f64606cf385945b2bec4ea"
        );
    }
}
