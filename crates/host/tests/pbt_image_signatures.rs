//! Seeded property tests for host::view_image::detect_image_mime_type signature validation.

use host::view_image::detect_image_mime_type;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }
}

#[test]
fn pbt_image_mime_and_signature_detection() {
    for seed in 0..300_u64 {
        let mut rng = Rng::new(seed);

        // Truncated GIF signatures (< 6 bytes) must NEVER be accepted as image/gif.
        for gif_hdr in [b"GIF87a".as_slice(), b"GIF89a".as_slice()] {
            let cut = rng.below(gif_hdr.len());
            assert_eq!(
                detect_image_mime_type(&gif_hdr[..cut]),
                None,
                "seed {seed}: truncated GIF header ({cut} bytes) wrongly accepted"
            );
            let mut full = gif_hdr.to_vec();
            for _ in 0..rng.below(16) {
                full.push((rng.next() & 0xFF) as u8);
            }
            assert_eq!(
                detect_image_mime_type(&full),
                Some("image/gif"),
                "seed {seed}: complete GIF header rejected"
            );
        }

        // Truncated PNG headers (< 8 bytes) must NEVER be accepted.
        let png_sig: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let cut = rng.below(png_sig.len());
        assert_eq!(detect_image_mime_type(&png_sig[..cut]), None);

        // Arbitrary random byte buffers never panic and only return known MIME types.
        let len = rng.below(64);
        let buf: Vec<u8> = (0..len).map(|_| (rng.next() & 0xFF) as u8).collect();
        if let Some(mime) = detect_image_mime_type(&buf) {
            assert!(
                matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp"),
                "seed {seed}: unexpected mime {mime}"
            );
        }
    }
}
