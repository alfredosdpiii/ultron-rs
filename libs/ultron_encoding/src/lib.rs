//! Pure-Rattle Base64, URI/percent-encoding, form-urlencoded, and RFC 3986 URL parsing.

#![forbid(unsafe_code)]

pub mod base64;
pub mod uri;
pub mod url;

pub use base64::{
    Base64Error, atob, buffer_from, decode_standard, decode_url, encode, encode_no_pad,
    encode_url, encode_url_padded,
};
pub use uri::{
    decode as uri_decode, decode_component as uri_decode_component,
    encode_component as uri_encode_component, encode_query_pairs, parse_query_pairs,
};
pub use url::{Url, UrlError, file_url_to_path, path_to_file_url};
