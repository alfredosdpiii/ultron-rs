//! Seeded property tests for CBOR round-trips and FrameDecoder arbitrary chunk-split invariance.

use protocol::{
    CborOptions, FrameDecoder, Value as CborValue, decode_cbor, encode_cbor, encode_frame,
};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut state = self.0;
        state = (state ^ (state >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        state = (state ^ (state >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        state ^ (state >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }
}

fn gen_cbor(rng: &mut Rng, depth: usize) -> CborValue {
    if depth == 0 {
        return match rng.below(5) {
            0 => CborValue::Null,
            1 => CborValue::Bool(rng.below(2) == 0),
            2 => CborValue::Int((rng.next() as i64) >> 16),
            3 => CborValue::text(format!("txt-{} 日本語 🔥", rng.below(20))),
            _ => CborValue::Bytes((0..rng.below(16)).map(|_| (rng.next() & 0xFF) as u8).collect()),
        };
    }
    match rng.below(4) {
        0 => CborValue::Array((0..rng.below(5)).map(|_| gen_cbor(rng, depth - 1)).collect()),
        1 => {
            let count = rng.below(5);
            let pairs = (0..count)
                .map(|idx| (format!("k{idx}"), gen_cbor(rng, depth - 1)))
                .collect();
            CborValue::Map(pairs)
        }
        _ => gen_cbor(rng, 0),
    }
}

fn check_frame_roundtrip(rng: &mut Rng, seed: u64) {
    let frame_count = 1 + rng.below(6);
    let mut payloads = Vec::new();
    let mut wire = Vec::new();
    for _ in 0..frame_count {
        let len = rng.below(128);
        let payload: Vec<u8> = (0..len).map(|_| (rng.next() & 0xFF) as u8).collect();
        wire.extend(encode_frame(&payload).unwrap());
        payloads.push(payload);
    }

    let mut decoder = FrameDecoder::new(4096).unwrap();
    let mut received = Vec::new();
    let mut pos = 0;
    while pos < wire.len() {
        let step = (1 + rng.below(9)).min(wire.len() - pos);
        received.extend(decoder.push(&wire[pos..pos + step]).unwrap());
        pos += step;
    }
    decoder.end().unwrap();
    assert_eq!(received, payloads, "seed {seed}: FrameDecoder chunk-split mismatch");

    let mut tiny = FrameDecoder::new(8).unwrap();
    let oversized = encode_frame(&[0u8; 32]).unwrap();
    assert!(
        tiny.push(&oversized).is_err(),
        "seed {seed}: oversized frame not rejected"
    );
}

#[test]
fn pbt_cbor_and_framing_roundtrip() {
    let opts = CborOptions::default();
    for seed in 0..300_u64 {
        let mut rng = Rng::new(seed);
        let val = gen_cbor(&mut rng, 3);
        let bytes = encode_cbor(&val, &opts).unwrap();
        let decoded = decode_cbor(&bytes, &opts).unwrap();
        assert_eq!(decoded, val, "seed {seed}: CBOR round-trip mismatch");

        let garbage_len = rng.below(64);
        let garbage: Vec<u8> = (0..garbage_len).map(|_| (rng.next() & 0xFF) as u8).collect();
        let _ = decode_cbor(&garbage, &opts);

        check_frame_roundtrip(&mut rng, seed);
    }
}
