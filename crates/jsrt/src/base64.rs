//! `btoa` / `Buffer.toString("base64")`, base64url, `atob`, and `Buffer.from(text, "base64")`.

pub use ultron_encoding::base64::{atob, buffer_from, encode, encode_url};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_standard_padded() {
        let cases: [(&[u8], &str); 7] = [
            (b"", ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"\xff\xfe\xfd\xfc", "//79/A=="),
            (b"\xff\xfe\xfd\x00", "//79AA=="),
            ("ü😀".as_bytes(), "w7zwn5iA"),
        ];
        for (bytes, want) in cases {
            assert_eq!(encode(bytes), want);
            assert_eq!(atob(want).as_deref(), Some(bytes));
        }
    }

    #[test]
    fn encode_url_unpadded() {
        assert_eq!(encode_url([0xfb, 0xff]), "-_8");
        assert_eq!(encode_url(b"f"), "Zg");
        assert_eq!(encode_url(br#"{"alg":"RS256"}"#), "eyJhbGciOiJSUzI1NiJ9");
    }

    #[test]
    fn atob_forgiving_rules() {
        let jwt = concat!(
            "eyJodHRwczovL2FwaS5vcGVuYWkuY29tL2F1dGgi",
            "OnsiY2hhdGdwdF9hY2NvdW50X2lkIjoiYWNjdF8xMjMifX0",
        );
        let want = br#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acct_123"}}"#;
        assert_eq!(atob(jwt).as_deref(), Some(&want[..]));
        assert_eq!(atob(&format!("{jwt}=")).as_deref(), Some(&want[..]));
        assert_eq!(atob(&format!("{jwt}==")), None);
        assert_eq!(atob(&jwt.replacen('Y', "-", 1)), None);
        assert_eq!(atob(" Zm9v\n\tYg ==").as_deref(), Some(&b"foob"[..]));
        assert_eq!(atob("Zg="), None);
        assert_eq!(atob("Z"), None);
        assert_eq!(atob("Zm9v\u{a0}"), None);
    }

    #[test]
    fn buffer_from_lenient() {
        assert_eq!(buffer_from("Zm9v\r\n"), b"foo");
        assert_eq!(buffer_from("Zm*9v!"), b"foo");
        assert_eq!(buffer_from("Zg==Zm9v"), b"f");
        assert_eq!(buffer_from("-_8"), [0xfb, 0xff]);
        assert_eq!(buffer_from("Z"), b"");
    }
}
