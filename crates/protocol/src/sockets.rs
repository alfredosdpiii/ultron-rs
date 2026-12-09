//! A server directory's socket file names: `<serverId>.sock` (the server's address clients connect to),
//! `control-<serverId>.sock` (its coordinator's control socket) and `server-<serverId>-<nonce>.sock` (one
//! generation's endpoint). A directory too long for those names uses [`Naming::Short`].

use crate::message::is_server_id;

const SUFFIX: &str = ".sock";
const GENERATION_PREFIX: &str = "server-";
/// The hex digits of a generation endpoint's nonce.
pub const NONCE_LEN: usize = 12;
/// The longest name a server directory holds: a generation endpoint's.
pub const LONGEST_NAME: usize = GENERATION_PREFIX.len() + 36 + 1 + NONCE_LEN + SUFFIX.len();

pub fn endpoint_name(server_id: &str) -> String {
    format!("{server_id}{SUFFIX}")
}

pub fn control_name(server_id: &str) -> String {
    format!("control-{server_id}{SUFFIX}")
}

pub fn generation_name(server_id: &str, nonce: &str) -> String {
    format!("{GENERATION_PREFIX}{server_id}-{nonce}{SUFFIX}")
}

/// Whether `file_name` is a generation endpoint of `server_id` in either [`Naming`].
pub fn is_generation_of(file_name: &str, server_id: &str) -> bool {
    let long = file_name
        .strip_prefix(GENERATION_PREFIX)
        .and_then(|rest| rest.strip_prefix(server_id))
        .is_some_and(|rest| rest.starts_with('-') && rest.ends_with(SUFFIX));
    let short = file_name
        .strip_prefix(SHORT_GENERATION)
        .and_then(|rest| rest.strip_prefix(compact(server_id).as_str()))
        .is_some_and(|nonce| nonce.len() == COMPACT_NONCE_LEN);
    long || short
}

/// The server ID an endpoint file name of either [`Naming`] carries; None for any other name.
pub fn server_id_of(file_name: &str) -> Option<String> {
    if let Some(id) = file_name.strip_suffix(SUFFIX).filter(|id| is_server_id(id)) {
        return Some(id.to_string());
    }
    file_name.strip_prefix(SHORT_ENDPOINT).and_then(expand)
}

const SHORT_ENDPOINT: char = 'e';
const SHORT_CONTROL: char = 'c';
const SHORT_GENERATION: char = 'g';
const COMPACT_ID_LEN: usize = 22;
const COMPACT_NONCE_LEN: usize = 8;
/// The longest [`Naming::Short`] name: a generation endpoint's.
pub const SHORT_LONGEST_NAME: usize = 1 + COMPACT_ID_LEN + COMPACT_NONCE_LEN;

/// How a socket directory names its sockets. `Short` carries the same server ID and nonce in base64url, for a
/// directory whose [`LONGEST_NAME`] paths would not fit in a Unix socket address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Naming {
    Long,
    Short,
}

impl Naming {
    pub const fn longest(self) -> usize {
        match self {
            Naming::Long => LONGEST_NAME,
            Naming::Short => SHORT_LONGEST_NAME,
        }
    }

    pub fn endpoint(self, server_id: &str) -> String {
        match self {
            Naming::Long => endpoint_name(server_id),
            Naming::Short => format!("{SHORT_ENDPOINT}{}", compact(server_id)),
        }
    }

    pub fn control(self, server_id: &str) -> String {
        match self {
            Naming::Long => control_name(server_id),
            Naming::Short => format!("{SHORT_CONTROL}{}", compact(server_id)),
        }
    }

    pub fn generation(self, server_id: &str, nonce: &str) -> String {
        match self {
            Naming::Long => generation_name(server_id, nonce),
            Naming::Short => format!("{SHORT_GENERATION}{}{}", compact(server_id), compact(nonce)),
        }
    }
}

fn compact(hex_with_dashes: &str) -> String {
    let hex = hex_with_dashes.replace('-', "");
    let bytes: Vec<u8> = (0..hex.len() / 2)
        .filter_map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok())
        .collect();
    jsrt::base64::encode_url(bytes)
}

fn expand(compact_id: &str) -> Option<String> {
    let bytes = jsrt::base64::buffer_from(compact_id);
    if compact_id.len() != COMPACT_ID_LEN || bytes.len() != 16 {
        return None;
    }
    let hex = jsrt::hash::hex(&bytes);
    let id = format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    );
    (is_server_id(&id) && compact(&id) == compact_id).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "00000000-0000-4000-8000-000000000000";

    #[test]
    fn protocol_socket_names_round_trip() {
        assert_eq!(server_id_of(&endpoint_name(ID)).as_deref(), Some(ID));
        assert_eq!(server_id_of(&control_name(ID)), None);
        assert_eq!(server_id_of("not-a-uuid.sock"), None);
        let generation = generation_name(ID, "0123456789ab");
        assert_eq!(generation.len(), LONGEST_NAME);
        assert!(is_generation_of(&generation, ID));
        assert!(!is_generation_of(&endpoint_name(ID), ID));
        assert_eq!(server_id_of(&generation), None);
    }

    #[test]
    fn protocol_short_socket_names_carry_the_server_id_in_at_most_the_short_length() {
        let id = "0b9e4f3c-0d7a-4c55-9a43-2d8f1b6f2a10";
        let short = Naming::Short;
        let generation = short.generation(id, "0123456789ab");
        assert_eq!(generation.len(), SHORT_LONGEST_NAME);
        assert!(short.endpoint(id).len() <= SHORT_LONGEST_NAME && short.control(id).len() <= SHORT_LONGEST_NAME);
        assert_eq!(
            server_id_of(&short.endpoint(id)).as_deref(),
            Some(id),
            "discovery reads the ID back"
        );
        assert_eq!(server_id_of(&short.control(id)), None);
        assert_eq!(server_id_of(&generation), None);
        assert!(is_generation_of(&generation, id));
        assert!(!is_generation_of(&generation, ID));
        assert!(!is_generation_of(&short.endpoint(id), id));
        assert_ne!(short.control(id), short.endpoint(id));
        assert_eq!(server_id_of("eAAAAAAAAAAAAAAAAAAAAAA"), None, "not a v4 UUID");
    }
}
