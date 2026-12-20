//! OS randomness, random hex, `crypto.randomUUID()`, and monotonic `uuidv7()`.

pub use ultron_hash::random::{fill, random_bytes as bytes, random_hex};
pub use ultron_hash::uuid::{Uuidv7, format_uuid, uuid_v4, uuid_v4_from, uuid_v7, uuid_v7_exact};

#[cfg(test)]
mod tests {
    use super::*;

    fn is_uuid(id: &str, version: u8) -> bool {
        let raw = id.as_bytes();
        id.len() == 36
            && [8, 13, 18, 23].iter().all(|index| raw[*index] == b'-')
            && raw[14] == version
            && matches!(raw[19], b'8' | b'9' | b'a' | b'b')
            && id
                .chars()
                .filter(|ch| *ch != '-')
                .all(|ch| matches!(ch, '0'..='9' | 'a'..='f'))
    }

    #[test]
    fn uuid_v4_bits() {
        assert_eq!(uuid_v4_from([0; 16]), "00000000-0000-4000-8000-000000000000");
        assert_eq!(uuid_v4_from([0xff; 16]), "ffffffff-ffff-4fff-bfff-ffffffffffff");
        let (first, second) = (uuid_v4(), uuid_v4());
        assert!(is_uuid(&first, b'4') && is_uuid(&second, b'4') && first != second);
    }

    #[test]
    fn uuid_v7_monotonic() {
        let mut generator = Uuidv7::default();
        let first = generator.generate(None, 1_735_787_045_678, [0x11; 16]);
        let second = generator.generate(None, 1_735_787_045_000, [0x22; 16]);
        assert!(is_uuid(&first, b'7') && is_uuid(&second, b'7'));
        assert_eq!(&first[..13], "019424f8-632e");
        assert_eq!(&second[..13], "019424f8-632e");
        assert!(second > first);

        let ids: Vec<String> = (0..50).map(|_| uuid_v7(1_735_787_045_678)).collect();
        assert!(ids.iter().all(|id| is_uuid(id, b'7')));
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
