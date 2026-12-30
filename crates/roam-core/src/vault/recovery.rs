use crate::vault::{SECRET_KEY_BYTES, SecretKey, VaultError, VaultErrorCode};
use zeroize::Zeroize;

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const BITS_PER_CHAR: usize = 5;
const KEY_TEXT_LEN: usize = (SECRET_KEY_BYTES * 8).div_ceil(BITS_PER_CHAR);
const UNUSED_TRAILING_BITS: usize = KEY_TEXT_LEN * BITS_PER_CHAR - SECRET_KEY_BYTES * 8;

/// Encodes a 32-byte vault key as Crockford Base32 in 4-character `-`-joined groups (52 chars).
pub fn recovery_key_text(key: &SecretKey) -> String {
    let mut grouped = String::with_capacity(KEY_TEXT_LEN + (KEY_TEXT_LEN / 4));
    let mut buffer: u32 = 0;
    let mut bits: usize = 0;
    let mut emitted: usize = 0;

    let mut push_digit = |idx: usize| {
        if emitted > 0 && emitted % 4 == 0 {
            grouped.push('-');
        }
        grouped.push(ALPHABET[idx] as char);
        emitted += 1;
    };

    for &byte in key.as_bytes() {
        buffer = ((buffer << 8) | u32::from(byte)) & 0x0fff;
        bits += 8;
        while bits >= BITS_PER_CHAR {
            bits -= BITS_PER_CHAR;
            push_digit(((buffer >> bits) & 31) as usize);
        }
    }
    if bits > 0 {
        push_digit(((buffer << (BITS_PER_CHAR - bits)) & 31) as usize);
    }
    grouped
}

fn parse_crockford_digits(text: &str) -> Result<[u8; KEY_TEXT_LEN], VaultError> {
    let mut values = [0u8; KEY_TEXT_LEN];
    let mut count = 0usize;

    for ch in text.chars() {
        if ch.is_whitespace() || ch == '-' {
            continue;
        }
        if count >= KEY_TEXT_LEN {
            values.zeroize();
            return Err(VaultError::new(
                VaultErrorCode::RecoveryKeyWrong,
                "recovery key has too many characters",
            ));
        }
        let normalized = match ch.to_ascii_uppercase() {
            'I' | 'L' => '1',
            'O' => '0',
            other => other,
        };
        let Some(val) = normalized
            .is_ascii()
            .then(|| ALPHABET.iter().position(|&c| c == normalized as u8).map(|i| i as u8))
            .flatten()
        else {
            values.zeroize();
            return Err(VaultError::new(
                VaultErrorCode::RecoveryKeyWrong,
                "recovery key contains invalid character",
            ));
        };
        values[count] = val;
        count += 1;
    }

    if count != KEY_TEXT_LEN {
        values.zeroize();
        return Err(VaultError::new(
            VaultErrorCode::RecoveryKeyWrong,
            "recovery key length is invalid",
        ));
    }

    // Reject non-zero unused trailing 4 bits so typos in the final character never silently decode.
    if (values[KEY_TEXT_LEN - 1] & ((1u8 << UNUSED_TRAILING_BITS) - 1)) != 0 {
        values.zeroize();
        return Err(VaultError::new(
            VaultErrorCode::RecoveryKeyWrong,
            "recovery key trailing bits must be zero",
        ));
    }
    Ok(values)
}

/// Decodes a Crockford Base32 recovery key string back into a 32-byte `SecretKey`.
/// Ignores whitespace and `-`, maps `I`/`L` -> `1` and `O` -> `0`, and rejects non-zero trailing 4 bits.
pub fn recovery_key_bytes(text: &str) -> Result<SecretKey, VaultError> {
    let mut values = parse_crockford_digits(text)?;
    let mut bytes = [0u8; SECRET_KEY_BYTES];
    let mut buffer: u32 = 0;
    let mut bits: usize = 0;
    let mut at = 0usize;

    for &val in &values {
        buffer = ((buffer << BITS_PER_CHAR) | u32::from(val)) & 0x1fff;
        bits += BITS_PER_CHAR;
        if bits >= 8 {
            bits -= 8;
            bytes[at] = ((buffer >> bits) & 0xff) as u8;
            at += 1;
        }
    }
    values.zeroize();
    let key = SecretKey::from_bytes(bytes);
    bytes.zeroize();
    Ok(key)
}
