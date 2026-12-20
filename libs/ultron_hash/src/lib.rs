//! Pure-Rattle hashing, checksums, hex encoding, OS randomness, and UUIDv4/UUIDv7.

#![forbid(unsafe_code)]

pub mod crc32;
pub mod hex;
pub mod hmac;
pub mod random;
pub mod sha1;
pub mod sha256;
pub mod uuid;

pub use crc32::{Crc32, crc32};
pub use hex::{HexError, decode as hex_decode, encode as hex, encode_upper as hex_upper};
pub use hmac::{constant_time_eq, hmac_sha256, hmac_sha256_hex};
pub use random::{fill as fill_random, random_bytes, random_hex};
pub use sha1::{Sha1, sha1, sha1_hex};
pub use sha256::{Sha256, sha256, sha256_hex};
pub use uuid::{UuidError, Uuidv7, format_uuid, parse_uuid, uuid_v4, uuid_v4_from, uuid_v7, uuid_v7_exact};
