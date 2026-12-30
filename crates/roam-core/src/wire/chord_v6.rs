use crate::id::MAX_SAFE_JS_INT;
pub use crate::wire::chord_v6_part::{
    COMPRESS_ABOVE_BYTES, DEFAULT_PART_DECODED_LIMIT, DEFAULT_PART_WIRE_LIMIT, PartLimits, WirePart, deflate_raw,
    inflate_raw_bounded, validate_segment_refs,
};
use crate::wire::codec_error::{CauseKind, PROTOCOL_VERSION, WireCodecError, WireError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub const FLAG_ORIGIN: u8 = 0x80;
pub const FLAG_TRACE: u8 = 0x40;
pub const FLAG_OLD_OR_EVENT_ACK: u8 = 0x20;
pub const KIND_MASK: u8 = !(FLAG_ORIGIN | FLAG_TRACE | FLAG_OLD_OR_EVENT_ACK);

pub const HOLD_FLAG_PRINCIPAL: u8 = 1;
pub const HOLD_FLAG_INCARNATION: u8 = 2;
pub const HOLD_FLAG_CHAIN: u8 = 4;
pub const HOLD_FLAG_LIMIT: u8 = 8;
pub const HOLD_FLAG_FOLLOWS: u8 = 16;
pub const HOLD_FLAG_REBIND: u8 = 32;
pub const HOLD_FLAGS_ALL: u8 = HOLD_FLAG_PRINCIPAL
    | HOLD_FLAG_INCARNATION
    | HOLD_FLAG_CHAIN
    | HOLD_FLAG_LIMIT
    | HOLD_FLAG_FOLLOWS
    | HOLD_FLAG_REBIND;

pub const PAYLOAD_PRESENT: u64 = 1;
pub const PAYLOAD_SEGMENTS: u64 = 2;

pub const NAME_LENGTH: usize = 256;
pub const CARRIER_MAX_KEYS: usize = 8;
pub const CARRIER_MAX_LEN: usize = 256;
pub const CHAIN_MAX: usize = 32;
pub const RETRY_HOPS_MAX: u64 = 16;

mod opt_segments_b64 {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(value: &Option<Vec<Vec<u8>>>, serializer: S) -> Result<S::Ok, S::Error> {
        match value {
            None => serializer.serialize_none(),
            Some(segs) => {
                let encoded: Vec<String> = segs.iter().map(|s| BASE64_STANDARD.encode(s)).collect();
                encoded.serialize(serializer)
            }
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Vec<Vec<u8>>>, D::Error> {
        let opt = Option::<Vec<String>>::deserialize(deserializer)?;
        match opt {
            None => Ok(None),
            Some(list) => list
                .into_iter()
                .map(|s| BASE64_STANDARD.decode(s).map_err(serde::de::Error::custom))
                .collect::<Result<Vec<_>, _>>()
                .map(Some),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowSet {
    pub members: Vec<u64>,
    pub n: u64,
}

impl FollowSet {
    pub fn validate(&self) -> Result<(), WireCodecError> {
        validate_safe_int(self.n, "follows.n")?;
        validate_safe_ints(&self.members, "follows.members")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreshMember {
    pub member: u64,
    pub n: u64,
}

impl FreshMember {
    pub fn validate(&self) -> Result<(), WireCodecError> {
        validate_safe_int(self.member, "fresh.member")?;
        validate_safe_int(self.n, "fresh.n")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireAddress {
    pub kind: String,
    pub params: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FailedMember {
    pub member: u64,
    pub error: WireError,
}

impl FailedMember {
    pub fn validate(&self) -> Result<(), WireCodecError> {
        validate_safe_int(self.member, "failed.member")?;
        self.error.validate()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundMember {
    pub member: u64,
    pub value: WirePart,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BoundEntry {
    pub hold: u64,
    pub granted: Vec<u64>,
    pub members: Vec<BoundMember>,
    pub failed: Vec<FailedMember>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows: Option<u64>,
}

impl BoundEntry {
    pub fn validate(&self) -> Result<(), WireCodecError> {
        validate_safe_int(self.hold, "bound.hold")?;
        validate_safe_ints(&self.granted, "bound.granted")?;
        for m in &self.members {
            validate_safe_int(m.member, "bound.member")?;
        }
        for f in &self.failed {
            f.validate()?;
        }
        if let Some(follows) = self.follows {
            validate_safe_int(follows, "bound.follows")?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateMember {
    pub member: u64,
    pub ops: WirePart,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateEntry {
    pub hold: u64,
    pub members: Vec<StateMember>,
    pub failed: Vec<FailedMember>,
    pub retired: Vec<u64>,
    pub fresh: Vec<FreshMember>,
}

impl StateEntry {
    pub fn validate(&self) -> Result<(), WireCodecError> {
        validate_safe_int(self.hold, "state.hold")?;
        for m in &self.members {
            validate_safe_int(m.member, "state.member")?;
        }
        for f in &self.failed {
            f.validate()?;
        }
        validate_safe_ints(&self.retired, "state.retired")?;
        for fr in &self.fresh {
            fr.validate()?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FailureCause {
    pub kind: CauseKind,
    pub error: WireError,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventEntry {
    pub hold: u64,
    pub member: u64,
    pub at: u64,
    pub value: WirePart,
}

impl EventEntry {
    pub fn validate(&self) -> Result<(), WireCodecError> {
        validate_safe_int(self.hold, "event.hold")?;
        validate_safe_int(self.member, "event.member")?;
        validate_safe_int(self.at, "event.at")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloPayload {
    pub protocol: u64,
    pub incarnation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<u64>,
}

impl HelloPayload {
    pub fn validate(&self) -> Result<(), WireCodecError> {
        if self.protocol != u64::from(PROTOCOL_VERSION) {
            return Err(WireCodecError::unsupported_version(PROTOCOL_VERSION, self.protocol));
        }
        validate_uuid(&self.incarnation)?;
        if let Some(window) = self.calls
            && (window == 0 || window > MAX_SAFE_JS_INT)
        {
            return Err(WireCodecError::invalid_args(
                "invalid_schema",
                "hello.calls window must be >= 1",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HoldPayload {
    pub hold: u64,
    #[serde(rename = "type")]
    pub type_name: String,
    pub version: u64,
    pub fingerprint: String,
    pub params: WirePart,
    pub address: WireAddress,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incarnation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows: Option<FollowSet>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rebind: bool,
}

impl HoldPayload {
    pub fn validate(&self) -> Result<(), WireCodecError> {
        validate_safe_int(self.hold, "hold")?;
        validate_name(&self.type_name, "hold.type")?;
        if self.version == 0 || self.version > MAX_SAFE_JS_INT {
            return Err(WireCodecError::invalid_args(
                "invalid_schema",
                "hold.version must be >= 1",
            ));
        }
        validate_fingerprint(&self.fingerprint)?;
        validate_name(&self.address.kind, "hold.address.kind")?;
        self.validate_optionals()
    }

    fn validate_optionals(&self) -> Result<(), WireCodecError> {
        if let Some(p) = &self.principal {
            validate_principal(p)?;
        }
        if let Some(inc) = &self.incarnation {
            validate_uuid(inc)?;
        }
        if let Some(ch) = &self.chain {
            validate_chain(ch)?;
        }
        if let Some(lim) = self.limit {
            validate_safe_int(lim, "hold.limit")?;
        }
        if let Some(fs) = &self.follows {
            fs.validate()?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallPayload {
    pub call: u64,
    pub hold: u64,
    pub method: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<WirePart>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_segments_b64")]
    pub segments: Option<Vec<Vec<u8>>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub old: bool,
}

impl CallPayload {
    pub fn validate(&self) -> Result<(), WireCodecError> {
        validate_safe_int(self.call, "call.call")?;
        validate_safe_int(self.hold, "call.hold")?;
        validate_safe_int(self.method, "call.method")?;
        if self.args.is_none() && self.segments.is_some() {
            return Err(WireCodecError::invalid_args(
                "invalid_schema",
                "call.segments cannot be set when args is absent",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultPayload {
    pub call: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<WirePart>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_segments_b64")]
    pub segments: Option<Vec<Vec<u8>>>,
}

impl ResultPayload {
    pub fn validate(&self) -> Result<(), WireCodecError> {
        validate_safe_int(self.call, "result.call")?;
        if self.value.is_none() && self.segments.is_some() {
            return Err(WireCodecError::invalid_args(
                "invalid_schema",
                "result.segments cannot be set when value is absent",
            ));
        }
        Ok(())
    }
}

pub type TraceCarrier = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChordFrame {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<TraceCarrier>,
    pub message: ChordMessage,
}

impl ChordFrame {
    pub fn new(message: ChordMessage) -> Self {
        Self {
            origin: None,
            trace: None,
            message,
        }
    }

    pub fn validate(&self) -> Result<(), WireCodecError> {
        self.validate_origin()?;
        if let Some(trace) = &self.trace {
            if !self.message.allows_trace() {
                return Err(WireCodecError::invalid_args(
                    "invalid_schema",
                    format!(
                        "message kind '{}' must not carry a trace carrier",
                        self.message.kind_name()
                    ),
                ));
            }
            validate_trace_carrier(trace)?;
        }
        self.message.validate()
    }

    fn validate_origin(&self) -> Result<(), WireCodecError> {
        match self.origin {
            Some(origin) if origin == 0 || origin > MAX_SAFE_JS_INT => Err(WireCodecError::invalid_args(
                "invalid_schema",
                format!("origin must be in 1..={MAX_SAFE_JS_INT}, got {origin}"),
            )),
            Some(_) if !self.message.allows_origin() => Err(WireCodecError::invalid_args(
                "invalid_schema",
                format!("message kind '{}' must not carry an origin", self.message.kind_name()),
            )),
            None if matches!(self.message, ChordMessage::Closed) => Err(WireCodecError::invalid_args(
                "invalid_schema",
                "closed message requires an origin >= 1",
            )),
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChordMessage {
    Hello(HelloPayload),
    Hold(Box<HoldPayload>),
    Release {
        hold: u64,
    },
    Call(CallPayload),
    Abort {
        call: u64,
    },
    Bound {
        holds: Vec<BoundEntry>,
    },
    State {
        holds: Vec<StateEntry>,
    },
    Failed {
        hold: u64,
        cause: FailureCause,
        #[serde(default, rename = "retryIn", skip_serializing_if = "Option::is_none")]
        retry_in: Option<u64>,
    },
    Result(ResultPayload),
    Error {
        call: u64,
        error: WireError,
    },
    Gone {
        hold: u64,
        error: WireError,
    },
    Retry {
        hold: u64,
        hops: u64,
    },
    Loading {
        hold: u64,
    },
    Ack {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        events: Option<u64>,
    },
    Closed,
    Ping,
    Pong,
    Revoke {
        revocation: Value,
    },
    Event {
        events: Vec<EventEntry>,
    },
    Follow {
        hold: u64,
        members: Vec<u64>,
        n: u64,
    },
    Principal {
        holds: Vec<u64>,
        principal: Map<String, Value>,
    },
}

impl ChordMessage {
    pub const fn kind_byte(&self) -> u8 {
        match self {
            Self::Hello(_) => 0x00,
            Self::Hold(_) => 0x01,
            Self::Release { .. } => 0x02,
            Self::Call(_) => 0x03,
            Self::Abort { .. } => 0x04,
            Self::Bound { .. } => 0x05,
            Self::State { .. } => 0x06,
            Self::Failed { .. } => 0x07,
            Self::Result(_) => 0x08,
            Self::Error { .. } => 0x09,
            Self::Gone { .. } => 0x0a,
            Self::Retry { .. } => 0x0b,
            Self::Loading { .. } => 0x0c,
            Self::Ack { .. } => 0x0d,
            Self::Closed => 0x0e,
            Self::Ping => 0x0f,
            Self::Pong => 0x10,
            Self::Revoke { .. } => 0x11,
            Self::Event { .. } => 0x12,
            Self::Follow { .. } => 0x13,
            Self::Principal { .. } => 0x14,
        }
    }

    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::Hello(_) => "hello",
            Self::Hold(_) => "hold",
            Self::Release { .. } => "release",
            Self::Call(_) => "call",
            Self::Abort { .. } => "abort",
            Self::Bound { .. } => "bound",
            Self::State { .. } => "state",
            Self::Failed { .. } => "failed",
            Self::Result(_) => "result",
            Self::Error { .. } => "error",
            Self::Gone { .. } => "gone",
            Self::Retry { .. } => "retry",
            Self::Loading { .. } => "loading",
            Self::Ack { .. } => "ack",
            Self::Closed => "closed",
            Self::Ping => "ping",
            Self::Pong => "pong",
            Self::Revoke { .. } => "revoke",
            Self::Event { .. } => "event",
            Self::Follow { .. } => "follow",
            Self::Principal { .. } => "principal",
        }
    }

    pub const fn allows_origin(&self) -> bool {
        !matches!(self, Self::Hello(_) | Self::Revoke { .. } | Self::Ping | Self::Pong)
    }

    pub const fn allows_trace(&self) -> bool {
        matches!(self, Self::Hold(_) | Self::Call(_))
    }

    pub fn validate(&self) -> Result<(), WireCodecError> {
        match self {
            Self::Hello(h) => h.validate(),
            Self::Hold(h) => h.validate(),
            Self::Call(c) => c.validate(),
            Self::Result(r) => r.validate(),
            Self::Bound { holds } => holds.iter().try_for_each(BoundEntry::validate),
            Self::State { holds } => holds.iter().try_for_each(StateEntry::validate),
            Self::Event { events } => events.iter().try_for_each(EventEntry::validate),
            _ => self.validate_control(),
        }
    }

    fn validate_control(&self) -> Result<(), WireCodecError> {
        match self {
            Self::Release { hold } | Self::Loading { hold } => validate_safe_int(*hold, "hold"),
            Self::Abort { call } => validate_safe_int(*call, "abort.call"),
            Self::Retry { hold, hops } => validate_retry(*hold, *hops),
            Self::Failed { hold, cause, retry_in } => validate_failed(*hold, cause, *retry_in),
            Self::Error { call, error } => validate_safe_int(*call, "error.call").and_then(|()| error.validate()),
            Self::Gone { hold, error } => validate_safe_int(*hold, "gone.hold").and_then(|()| error.validate()),
            Self::Ack { events } => validate_ack(*events),
            Self::Follow { hold, members, n } => validate_follow(*hold, members, *n),
            Self::Principal { holds, principal } => {
                validate_safe_ints(holds, "principal.holds").and_then(|()| validate_principal(principal))
            }
            Self::Closed | Self::Ping | Self::Pong | Self::Revoke { .. } => Ok(()),
            _ => Ok(()),
        }
    }
}

fn validate_retry(hold: u64, hops: u64) -> Result<(), WireCodecError> {
    validate_safe_int(hold, "retry.hold")?;
    if hops == 0 || hops > RETRY_HOPS_MAX {
        return Err(WireCodecError::invalid_args(
            "invalid_schema",
            format!("retry.hops must be in 1..={RETRY_HOPS_MAX}, got {hops}"),
        ));
    }
    Ok(())
}

fn validate_failed(hold: u64, cause: &FailureCause, retry_in: Option<u64>) -> Result<(), WireCodecError> {
    validate_safe_int(hold, "failed.hold")?;
    cause.error.validate()?;
    if let Some(r) = retry_in {
        validate_safe_int(r, "failed.retryIn")?;
    }
    Ok(())
}

fn validate_ack(events: Option<u64>) -> Result<(), WireCodecError> {
    if let Some(n) = events
        && (n == 0 || n > MAX_SAFE_JS_INT)
    {
        return Err(WireCodecError::invalid_args(
            "invalid_schema",
            "ack.events must be >= 1",
        ));
    }
    Ok(())
}

fn validate_follow(hold: u64, members: &[u64], n: u64) -> Result<(), WireCodecError> {
    validate_safe_int(hold, "follow.hold")?;
    validate_safe_int(n, "follow.n")?;
    validate_safe_ints(members, "follow.members")
}

fn validate_chain(chain: &[String]) -> Result<(), WireCodecError> {
    if chain.len() > CHAIN_MAX {
        return Err(WireCodecError::invalid_args(
            "limit_exceeded",
            format!("hold.chain length {} exceeds max {CHAIN_MAX}", chain.len()),
        ));
    }
    chain.iter().try_for_each(|item| validate_uuid(item))
}

pub fn validate_safe_int(value: u64, field: &str) -> Result<(), WireCodecError> {
    if value > MAX_SAFE_JS_INT {
        return Err(WireCodecError::invalid_args(
            "invalid_schema",
            format!("{field} exceeds MAX_SAFE_JS_INT"),
        ));
    }
    Ok(())
}

fn validate_safe_ints(values: &[u64], field: &str) -> Result<(), WireCodecError> {
    values.iter().try_for_each(|&v| validate_safe_int(v, field))
}

pub fn validate_name(value: &str, field: &str) -> Result<(), WireCodecError> {
    if value.chars().count() > NAME_LENGTH {
        return Err(WireCodecError::invalid_args(
            "limit_exceeded",
            format!("{field} exceeds NAME_LENGTH ({NAME_LENGTH})"),
        ));
    }
    Ok(())
}

pub fn validate_fingerprint(value: &str) -> Result<(), WireCodecError> {
    let bytes = value.as_bytes();
    if bytes.len() != 16 || !bytes.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(WireCodecError::invalid_args(
            "invalid_hex",
            "fingerprint must be 16 lowercase hex characters",
        ));
    }
    Ok(())
}

pub fn validate_uuid(value: &str) -> Result<(), WireCodecError> {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return Err(WireCodecError::invalid_args(
            "invalid_uuid",
            "incarnation must be a 36-char lowercase UUID",
        ));
    }
    for (idx, &b) in bytes.iter().enumerate() {
        let is_dash = matches!(idx, 8 | 13 | 18 | 23);
        if is_dash && b != b'-' {
            return Err(WireCodecError::invalid_args(
                "invalid_uuid",
                "UUID missing dash separator",
            ));
        }
        if !is_dash && !matches!(b, b'0'..=b'9' | b'a'..=b'f') {
            return Err(WireCodecError::invalid_args(
                "invalid_uuid",
                "UUID must contain lowercase hex digits",
            ));
        }
    }
    Ok(())
}

pub fn validate_principal(principal: &Map<String, Value>) -> Result<(), WireCodecError> {
    match principal.get("kind") {
        Some(Value::String(_)) => Ok(()),
        _ => Err(WireCodecError::invalid_args(
            "invalid_schema",
            "principal must be a JSON object with a string 'kind' field",
        )),
    }
}

pub fn validate_trace_carrier(trace: &TraceCarrier) -> Result<(), WireCodecError> {
    if trace.len() > CARRIER_MAX_KEYS {
        return Err(WireCodecError::invalid_args(
            "limit_exceeded",
            format!("trace carrier has {} keys; max is {CARRIER_MAX_KEYS}", trace.len()),
        ));
    }
    for (k, v) in trace {
        let bad_key = k.is_empty() || k.len() > CARRIER_MAX_LEN || !k.bytes().all(|b| (0x21..=0x7e).contains(&b));
        if bad_key {
            return Err(WireCodecError::invalid_args(
                "invalid_schema",
                "trace carrier keys must be 1..=256 printable non-space ASCII bytes",
            ));
        }
        if v.len() > CARRIER_MAX_LEN || !v.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
            return Err(WireCodecError::invalid_args(
                "invalid_schema",
                "trace carrier values must be <=256 printable ASCII bytes",
            ));
        }
    }
    Ok(())
}
