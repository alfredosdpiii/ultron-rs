//! Canonical UUID formatting, parsing, UUIDv4, and monotonic UUIDv7.

use std::fmt;
use std::sync::{Mutex, PoisonError};

const MAX_UUID_V7_TIMESTAMP: i64 = 0xffff_ffff_ffff;
const MAX_SEQUENCE: u64 = (1 << 41) - 1;
const HYPHEN_POSITIONS: [usize; 4] = [8, 13, 18, 23];

/// Errors returned by [`parse_uuid`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UuidError {
    InvalidLength(usize),
    MissingHyphen(usize),
    InvalidHex,
}

impl fmt::Display for UuidError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength(len) => write!(formatter, "expected 36-byte UUID, got {len}"),
            Self::MissingHyphen(pos) => write!(formatter, "expected '-' at offset {pos}"),
            Self::InvalidHex => write!(formatter, "UUID contains invalid hexadecimal characters"),
        }
    }
}

impl std::error::Error for UuidError {}

/// Formats 16 bytes in canonical lowercase `8-4-4-4-12` UUID notation.
pub fn format_uuid(bytes: &[u8; 16]) -> String {
    let encoded = crate::hex::encode(bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &encoded[..8],
        &encoded[8..12],
        &encoded[12..16],
        &encoded[16..20],
        &encoded[20..]
    )
}

/// Parses a canonical 36-character `8-4-4-4-12` UUID string into 16 bytes.
pub fn parse_uuid(text: &str) -> Result<[u8; 16], UuidError> {
    let raw = text.as_bytes();
    if raw.len() != 36 {
        return Err(UuidError::InvalidLength(raw.len()));
    }

    for position in HYPHEN_POSITIONS {
        if raw[position] != b'-' {
            return Err(UuidError::MissingHyphen(position));
        }
    }

    let compact = format!(
        "{}{}{}{}{}",
        &text[..8],
        &text[9..13],
        &text[14..18],
        &text[19..23],
        &text[24..36]
    );
    let decoded = crate::hex::decode(&compact).map_err(|_| UuidError::InvalidHex)?;
    let mut output = [0u8; 16];
    output.copy_from_slice(&decoded);
    Ok(output)
}

/// Builds a version-4 UUID from 16 random bytes by setting RFC 4122 version and variant bits.
pub fn uuid_v4_from(mut bytes: [u8; 16]) -> String {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format_uuid(&bytes)
}

/// Generates a fresh random version-4 UUID.
pub fn uuid_v4() -> String {
    uuid_v4_from(crate::random::random_bytes())
}

/// Monotonic UUIDv7 generator matching `@ultron/ai`: 48-bit Unix millisecond timestamp
/// that never moves backwards, followed by a 41-bit monotonically increasing sequence.
#[derive(Debug)]
pub struct Uuidv7 {
    last_ordinary: i64,
    sequence: Option<u64>,
}

impl Default for Uuidv7 {
    fn default() -> Self {
        Self::new()
    }
}

impl Uuidv7 {
    pub const fn new() -> Self {
        Self {
            last_ordinary: -1,
            sequence: None,
        }
    }

    /// Generates an ID at `explicit` timestamp (without advancing the ordinary clock)
    /// or at `now_ms` clamped to never move before the previous ordinary ID.
    pub fn generate(&mut self, explicit: Option<i64>, now_ms: i64, mut bytes: [u8; 16]) -> String {
        let timestamp = match explicit {
            Some(at_ms) => at_ms,
            None => {
                self.last_ordinary = now_ms.max(self.last_ordinary);
                self.last_ordinary
            }
        }
        .clamp(0, MAX_UUID_V7_TIMESTAMP);

        let sequence = match self.sequence {
            None => seed_sequence(&bytes[1..6]),
            // Wrap instead of failing long-running sessions after 2^41 generated IDs.
            Some(current) if current == MAX_SEQUENCE => 0,
            Some(current) => current + 1,
        };
        self.sequence = Some(sequence);

        pack_timestamp(&mut bytes, timestamp as u64);
        pack_sequence(&mut bytes, sequence);
        format_uuid(&bytes)
    }
}

fn seed_sequence(seed_bytes: &[u8]) -> u64 {
    let mut value = 0u64;
    for &byte in seed_bytes {
        value = (value << 8) | u64::from(byte);
    }
    value
}

fn pack_timestamp(bytes: &mut [u8; 16], timestamp_ms: u64) {
    for (index, slot) in bytes.iter_mut().take(6).enumerate() {
        let shift = (5 - index) * 8;
        *slot = (timestamp_ms >> shift) as u8;
    }
}

fn pack_sequence(bytes: &mut [u8; 16], sequence: u64) {
    bytes[6] = 0x70 | ((sequence >> 37) & 0x0f) as u8;
    bytes[7] = (sequence >> 29) as u8;
    bytes[8] = 0x80 | ((sequence >> 23) & 0x3f) as u8;
    bytes[9] = (sequence >> 15) as u8;
    bytes[10] = (sequence >> 7) as u8;
    bytes[11] = (((sequence & 0x7f) << 1) as u8) | (bytes[11] & 0x01);
}

static GENERATOR: Mutex<Uuidv7> = Mutex::new(Uuidv7::new());

/// Generates a UUIDv7 at `now_ms` from the process-wide monotonic generator.
pub fn uuid_v7(now_ms: i64) -> String {
    let mut generator = GENERATOR.lock().unwrap_or_else(PoisonError::into_inner);
    generator.generate(None, now_ms, crate::random::random_bytes())
}

/// Generates a follower UUIDv7 pinned to `at_ms` without shifting the ordinary clock.
pub fn uuid_v7_exact(at_ms: i64) -> String {
    let mut generator = GENERATOR.lock().unwrap_or_else(PoisonError::into_inner);
    generator.generate(Some(at_ms), 0, crate::random::random_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_valid_uuid(id: &str, version_digit: u8) -> bool {
        let raw = id.as_bytes();
        id.len() == 36
            && HYPHEN_POSITIONS.iter().all(|&pos| raw[pos] == b'-')
            && raw[14] == version_digit
            && matches!(raw[19], b'8' | b'9' | b'a' | b'b')
            && id
                .bytes()
                .filter(|&byte| byte != b'-')
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    }

    #[test]
    fn uuid_v4_round_trips() {
        assert_eq!(uuid_v4_from([0; 16]), "00000000-0000-4000-8000-000000000000");
        assert_eq!(uuid_v4_from([0xff; 16]), "ffffffff-ffff-4fff-bfff-ffffffffffff");

        let first = uuid_v4();
        let second = uuid_v4();
        assert!(is_valid_uuid(&first, b'4'));
        assert!(is_valid_uuid(&second, b'4'));
        assert_ne!(first, second);

        let parsed = parse_uuid(&first).unwrap();
        assert_eq!(format_uuid(&parsed), first);
    }

    #[test]
    fn uuid_v7_is_monotonic() {
        let mut generator = Uuidv7::default();
        let first = generator.generate(None, 1_735_787_045_678, [0x11; 16]);
        let second = generator.generate(None, 1_735_787_045_000, [0x22; 16]);

        assert!(is_valid_uuid(&first, b'7'));
        assert!(is_valid_uuid(&second, b'7'));
        assert_eq!(&first[..13], "019424f8-632e");
        assert_eq!(&second[..13], "019424f8-632e");
        assert!(second > first);

        let mut fixture = Uuidv7::new();
        assert_eq!(
            fixture.generate(None, 0x0123_4567_89ab, [0; 16]),
            "01234567-89ab-7000-8000-000000000000"
        );
        assert_eq!(
            fixture.generate(None, 0x0123_4567_89ab, [0; 16]),
            "01234567-89ab-7000-8000-000200000000"
        );
        assert!(fixture.generate(Some(-1), 0, [0; 16]).starts_with("00000000-0000-7"));
        assert!(fixture.generate(Some(i64::MAX), 0, [0; 16]).starts_with("ffffffff-ffff-7"));
    }

    #[test]
    fn uuid_v7_exact_keeps_clock() {
        let mut generator = Uuidv7::new();
        let follower = generator.generate(Some(2_000), 0, [0; 16]);
        let ordinary = generator.generate(None, 1_000, [0; 16]);
        let clamped = generator.generate(None, -5, [0; 16]);

        assert!(follower.starts_with("00000000-07d0-7"));
        assert!(ordinary.starts_with("00000000-03e8-7"));
        assert!(clamped.starts_with("00000000-03e8-7"));
    }
}
