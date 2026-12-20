//! `utils/hash.ts`.

const HASH_SEED_HIGH: u32 = 0xdead_beef;
const HASH_SEED_LOW: u32 = 0x41c6_ce57;
const MUL_PRIMARY: u32 = 2_654_435_761;
const MUL_SECONDARY: u32 = 1_597_334_677;
const MIX_PRIMARY: u32 = 2_246_822_507;
const MIX_SECONDARY: u32 = 3_266_489_909;

/// `shortHash`: a fast deterministic 53-bit hash of the UTF-16 code units, in base 36.
pub fn short_hash(text: &str) -> String {
    let mut hash_high: u32 = HASH_SEED_HIGH;
    let mut hash_low: u32 = HASH_SEED_LOW;

    for unit in text.encode_utf16() {
        let code = u32::from(unit);
        hash_high = (hash_high ^ code).wrapping_mul(MUL_PRIMARY);
        hash_low = (hash_low ^ code).wrapping_mul(MUL_SECONDARY);
    }

    hash_high = (hash_high ^ (hash_high >> 16)).wrapping_mul(MIX_PRIMARY)
        ^ (hash_low ^ (hash_low >> 13)).wrapping_mul(MIX_SECONDARY);
    hash_low = (hash_low ^ (hash_low >> 16)).wrapping_mul(MIX_PRIMARY)
        ^ (hash_high ^ (hash_high >> 13)).wrapping_mul(MIX_SECONDARY);

    format!("{}{}", radix36(hash_low), radix36(hash_high))
}

fn radix36(mut value: u32) -> String {
    if value == 0 {
        return "0".into();
    }

    let mut digits = Vec::new();
    while value > 0 {
        digits.push(char::from_digit(value % 36, 36).unwrap_or('0'));
        value /= 36;
    }

    digits.iter().rev().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_hash_is_deterministic_base36() {
        let empty = short_hash("");
        assert!(!empty.is_empty());
        assert!(empty.chars().all(|ch| ch.is_ascii_alphanumeric()));
        assert_eq!(short_hash("hello"), short_hash("hello"));
        assert_ne!(short_hash("hello"), short_hash("world"));
    }
}
