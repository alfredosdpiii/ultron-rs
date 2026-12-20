//! `encodeURIComponent`, `decodeURIComponent`, and WHATWG percent-decoding.

pub use ultron_encoding::uri::{decode, decode_component, encode_component};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_round_trip() {
        assert_eq!(
            encode_component("a b/c?d=é!'()*~"),
            "a%20b%2Fc%3Fd%3D%C3%A9!'()*~"
        );
        assert_eq!(decode("a%20b%zz%2"), "a b%zz%2");
        assert_eq!(decode_component("a%20%C3%A9").as_deref(), Some("a é"));
        assert_eq!(decode_component("a%zz"), None);
        assert_eq!(decode_component("%C3"), None);
    }
}
