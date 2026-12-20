//! OS cryptographic randomness without unsafe code or external crates.

use std::fs::File;
use std::io::Read;

/// Fills `buffer` from `/dev/urandom`. Panics if the OS random source is unavailable
/// so callers can never silently receive all-zero tokens or IDs.
pub fn fill(buffer: &mut [u8]) {
    if buffer.is_empty() {
        return;
    }

    let mut source = File::open("/dev/urandom").expect("OS random source /dev/urandom unavailable");
    source
        .read_exact(buffer)
        .expect("failed to read random bytes from /dev/urandom");
}

/// Returns `N` cryptographically random bytes from the OS source.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut output = [0u8; N];
    fill(&mut output);
    output
}

/// Returns `2 * byte_count` lowercase hex characters of random bytes.
pub fn random_hex(byte_count: usize) -> String {
    let mut buffer = vec![0u8; byte_count];
    fill(&mut buffer);
    crate::hex::encode(&buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_hex_produces_requested_length() {
        let token = random_hex(24);
        assert_eq!(token.len(), 48);
        assert!(token.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(random_hex(0), "");
    }

    #[test]
    fn random_bytes_differ() {
        let first: [u8; 32] = random_bytes();
        let second: [u8; 32] = random_bytes();
        assert_ne!(first, second);
    }
}
