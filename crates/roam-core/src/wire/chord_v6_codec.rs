use crate::wire::chord_v6::{
    BoundEntry, BoundMember, CallPayload, ChordFrame, ChordMessage, EventEntry, FLAG_OLD_OR_EVENT_ACK, FLAG_ORIGIN,
    FLAG_TRACE, FailureCause, FollowSet, FreshMember, HOLD_FLAG_CHAIN, HOLD_FLAG_FOLLOWS, HOLD_FLAG_INCARNATION,
    HOLD_FLAG_LIMIT, HOLD_FLAG_PRINCIPAL, HOLD_FLAG_REBIND, HOLD_FLAGS_ALL, HelloPayload, HoldPayload, KIND_MASK,
    ResultPayload, StateEntry, StateMember, TraceCarrier, WireAddress,
};
use crate::wire::chord_v6_io::{BinaryReader, BinaryWriter};
pub use crate::wire::chord_v6_io::{decode_hex, encode_hex};
use crate::wire::codec_error::{CauseKind, WireCodecError, WireError};
use serde_json::{Map, Value};

trait BinaryEncode {
    fn encode_bin(&self, w: &mut BinaryWriter) -> Result<(), WireCodecError>;
}

pub fn encode_frame(frame: &ChordFrame) -> Result<Vec<u8>, WireCodecError> {
    frame.validate()?;
    let mut writer = BinaryWriter::with_capacity(128);
    let mut kind_byte = frame.message.kind_byte();
    if frame.origin.is_some() {
        kind_byte |= FLAG_ORIGIN;
    }
    if frame.trace.is_some() {
        kind_byte |= FLAG_TRACE;
    }
    if has_old_or_event_ack(&frame.message) {
        kind_byte |= FLAG_OLD_OR_EVENT_ACK;
    }
    writer.push_byte(kind_byte);
    if let Some(origin) = frame.origin {
        writer.write_varint(origin)?;
    }
    if let Some(trace) = &frame.trace {
        writer.write_json(trace)?;
    }
    frame.message.encode_bin(&mut writer)?;
    Ok(writer.into_bytes())
}

pub fn decode_frame(bytes: &[u8]) -> Result<ChordFrame, WireCodecError> {
    let mut reader = BinaryReader::new(bytes);
    let kind_byte = reader.read_byte()?;
    let raw_kind = kind_byte & KIND_MASK;
    let has_old = (kind_byte & FLAG_OLD_OR_EVENT_ACK) != 0;
    if raw_kind > 0x14 || (has_old && raw_kind != 0x03 && raw_kind != 0x0d) {
        return Err(WireCodecError::invalid_args(
            "unknown_kind",
            format!("unknown Chord wire kind byte 0x{kind_byte:02x}"),
        ));
    }
    let origin = if (kind_byte & FLAG_ORIGIN) != 0 {
        Some(reader.read_varint()?)
    } else {
        None
    };
    let trace = if (kind_byte & FLAG_TRACE) != 0 {
        Some(reader.read_json::<TraceCarrier>()?)
    } else {
        None
    };
    let message = decode_message(raw_kind, has_old, &mut reader)?;
    reader.expect_end()?;
    let frame = ChordFrame { origin, trace, message };
    frame.validate()?;
    Ok(frame)
}

fn has_old_or_event_ack(message: &ChordMessage) -> bool {
    matches!(
        message,
        ChordMessage::Call(CallPayload { old: true, .. }) | ChordMessage::Ack { events: Some(_) }
    )
}

impl BinaryEncode for ChordMessage {
    fn encode_bin(&self, w: &mut BinaryWriter) -> Result<(), WireCodecError> {
        match self {
            Self::Hello(h) => h.encode_bin(w),
            Self::Hold(h) => h.encode_bin(w),
            Self::Call(c) => c.encode_bin(w),
            Self::Result(r) => r.encode_bin(w),
            Self::Bound { holds } => w.write_list(holds, BinaryEncode::encode_bin),
            Self::State { holds } => w.write_list(holds, BinaryEncode::encode_bin),
            Self::Event { events } => w.write_list(events, BinaryEncode::encode_bin),
            _ => encode_control_message(self, w),
        }
    }
}

fn encode_control_message(message: &ChordMessage, w: &mut BinaryWriter) -> Result<(), WireCodecError> {
    match message {
        ChordMessage::Release { hold } | ChordMessage::Loading { hold } => w.write_varint(*hold),
        ChordMessage::Abort { call } => w.write_varint(*call),
        ChordMessage::Retry { hold, hops } => {
            w.write_varint(*hold)?;
            w.write_varint(*hops)
        }
        ChordMessage::Failed { hold, cause, retry_in } => {
            w.write_varint(*hold)?;
            w.push_byte(cause.kind.to_byte());
            w.write_json(&cause.error)?;
            let encoded = match retry_in {
                None => 0,
                Some(ms) => ms
                    .checked_add(1)
                    .ok_or_else(|| WireCodecError::invalid_args("invalid_schema", "retryIn overflow"))?,
            };
            w.write_varint(encoded)
        }
        ChordMessage::Error { call, error } => {
            w.write_varint(*call)?;
            w.write_json(error)
        }
        ChordMessage::Gone { hold, error } => {
            w.write_varint(*hold)?;
            w.write_json(error)
        }
        ChordMessage::Revoke { revocation } => w.write_json(revocation),
        ChordMessage::Follow { hold, members, n } => {
            w.write_varint(*hold)?;
            w.write_indexes(members)?;
            w.write_varint(*n)
        }
        ChordMessage::Principal { holds, principal } => {
            w.write_indexes(holds)?;
            w.write_json(principal)
        }
        ChordMessage::Ack { events: Some(count) } => w.write_varint(*count),
        ChordMessage::Ack { events: None } | ChordMessage::Closed | ChordMessage::Ping | ChordMessage::Pong => Ok(()),
        _ => Ok(()),
    }
}

impl BinaryEncode for HelloPayload {
    fn encode_bin(&self, w: &mut BinaryWriter) -> Result<(), WireCodecError> {
        w.write_varint(self.protocol)?;
        w.write_uuid(&self.incarnation)?;
        w.write_varint(self.calls.unwrap_or(0))
    }
}

impl BinaryEncode for HoldPayload {
    fn encode_bin(&self, w: &mut BinaryWriter) -> Result<(), WireCodecError> {
        w.write_varint(self.hold)?;
        w.write_str(&self.type_name)?;
        w.write_varint(self.version)?;
        w.write_hex_fixed(&self.fingerprint, 8)?;
        w.write_part(&self.params)?;
        w.write_str(&self.address.kind)?;
        w.write_json(&self.address.params)?;
        w.push_byte(self.flags_byte());
        self.encode_optionals(w)
    }
}

impl HoldPayload {
    fn flags_byte(&self) -> u8 {
        let mut flags = 0u8;
        if self.principal.is_some() {
            flags |= HOLD_FLAG_PRINCIPAL;
        }
        if self.incarnation.is_some() {
            flags |= HOLD_FLAG_INCARNATION;
        }
        if self.chain.is_some() {
            flags |= HOLD_FLAG_CHAIN;
        }
        if self.limit.is_some() {
            flags |= HOLD_FLAG_LIMIT;
        }
        if self.follows.is_some() {
            flags |= HOLD_FLAG_FOLLOWS;
        }
        if self.rebind {
            flags |= HOLD_FLAG_REBIND;
        }
        flags
    }

    fn encode_optionals(&self, w: &mut BinaryWriter) -> Result<(), WireCodecError> {
        if let Some(principal) = &self.principal {
            w.write_json(principal)?;
        }
        if let Some(incarnation) = &self.incarnation {
            w.write_uuid(incarnation)?;
        }
        if let Some(chain) = &self.chain {
            w.write_varint(chain.len() as u64)?;
            for item in chain {
                w.write_uuid(item)?;
            }
        }
        if let Some(limit) = self.limit {
            w.write_varint(limit)?;
        }
        if let Some(follows) = &self.follows {
            w.write_indexes(&follows.members)?;
            w.write_varint(follows.n)?;
        }
        Ok(())
    }
}

impl BinaryEncode for CallPayload {
    fn encode_bin(&self, w: &mut BinaryWriter) -> Result<(), WireCodecError> {
        w.write_varint(self.call)?;
        w.write_varint(self.hold)?;
        w.write_varint(self.method)?;
        w.write_payload(self.args.as_ref(), self.segments.as_deref())
    }
}

impl BinaryEncode for ResultPayload {
    fn encode_bin(&self, w: &mut BinaryWriter) -> Result<(), WireCodecError> {
        w.write_varint(self.call)?;
        w.write_payload(self.value.as_ref(), self.segments.as_deref())
    }
}

impl BinaryEncode for BoundEntry {
    fn encode_bin(&self, w: &mut BinaryWriter) -> Result<(), WireCodecError> {
        w.write_varint(self.hold)?;
        w.write_indexes(&self.granted)?;
        w.write_varint(self.members.len() as u64)?;
        for m in &self.members {
            w.write_varint(m.member)?;
            w.write_part(&m.value)?;
        }
        let flags = (self.failed.len() as u64) * 2 + u64::from(self.follows.is_some());
        w.write_varint(flags)?;
        w.write_failed_entries(&self.failed)?;
        if let Some(follows) = self.follows {
            w.write_varint(follows)?;
        }
        Ok(())
    }
}

impl BinaryEncode for StateEntry {
    fn encode_bin(&self, w: &mut BinaryWriter) -> Result<(), WireCodecError> {
        w.write_varint(self.hold)?;
        w.write_varint(self.members.len() as u64)?;
        for m in &self.members {
            w.write_varint(m.member)?;
            w.write_part(&m.ops)?;
        }
        let flags = (self.failed.len() as u64) * 4
            + u64::from(!self.retired.is_empty())
            + if self.fresh.is_empty() { 0 } else { 2 };
        w.write_varint(flags)?;
        w.write_failed_entries(&self.failed)?;
        if !self.retired.is_empty() {
            w.write_indexes(&self.retired)?;
        }
        if !self.fresh.is_empty() {
            w.write_varint(self.fresh.len() as u64)?;
            for fr in &self.fresh {
                w.write_varint(fr.member)?;
                w.write_varint(fr.n)?;
            }
        }
        Ok(())
    }
}

impl BinaryEncode for EventEntry {
    fn encode_bin(&self, w: &mut BinaryWriter) -> Result<(), WireCodecError> {
        w.write_varint(self.hold)?;
        w.write_varint(self.member)?;
        w.write_varint(self.at)?;
        w.write_part(&self.value)
    }
}

fn decode_message(kind: u8, has_old: bool, r: &mut BinaryReader<'_>) -> Result<ChordMessage, WireCodecError> {
    match kind {
        0x00 => decode_hello(r),
        0x01 => decode_hold(r),
        0x03 => decode_call(has_old, r),
        0x05 => r
            .read_list(decode_bound_entry)
            .map(|holds| ChordMessage::Bound { holds }),
        0x06 => r
            .read_list(decode_state_entry)
            .map(|holds| ChordMessage::State { holds }),
        0x07 => decode_failed(r),
        0x12 => r
            .read_list(decode_event_entry)
            .map(|events| ChordMessage::Event { events }),
        _ => decode_control_message(kind, has_old, r),
    }
}

fn decode_control_message(kind: u8, has_old: bool, r: &mut BinaryReader<'_>) -> Result<ChordMessage, WireCodecError> {
    match kind {
        0x02 => Ok(ChordMessage::Release { hold: r.read_varint()? }),
        0x04 => Ok(ChordMessage::Abort { call: r.read_varint()? }),
        0x08 => decode_result(r),
        0x09 => Ok(ChordMessage::Error {
            call: r.read_varint()?,
            error: r.read_json()?,
        }),
        0x0a => Ok(ChordMessage::Gone {
            hold: r.read_varint()?,
            error: r.read_json()?,
        }),
        0x0b => Ok(ChordMessage::Retry {
            hold: r.read_varint()?,
            hops: r.read_varint()?,
        }),
        0x0c => Ok(ChordMessage::Loading { hold: r.read_varint()? }),
        0x0d => Ok(ChordMessage::Ack {
            events: if has_old { Some(r.read_varint()?) } else { None },
        }),
        0x0e => Ok(ChordMessage::Closed),
        0x0f => Ok(ChordMessage::Ping),
        0x10 => Ok(ChordMessage::Pong),
        0x11 => Ok(ChordMessage::Revoke {
            revocation: r.read_json()?,
        }),
        0x13 => Ok(ChordMessage::Follow {
            hold: r.read_varint()?,
            members: r.read_varint_list()?,
            n: r.read_varint()?,
        }),
        0x14 => Ok(ChordMessage::Principal {
            holds: r.read_varint_list()?,
            principal: r.read_json::<Map<String, Value>>()?,
        }),
        _ => Err(WireCodecError::invalid_args(
            "unknown_kind",
            format!("unknown Chord wire kind 0x{kind:02x}"),
        )),
    }
}

fn decode_hello(r: &mut BinaryReader<'_>) -> Result<ChordMessage, WireCodecError> {
    let protocol = r.read_varint()?;
    let incarnation = r.read_uuid()?;
    let calls_raw = r.read_varint()?;
    Ok(ChordMessage::Hello(HelloPayload {
        protocol,
        incarnation,
        calls: if calls_raw == 0 { None } else { Some(calls_raw) },
    }))
}

fn decode_hold(r: &mut BinaryReader<'_>) -> Result<ChordMessage, WireCodecError> {
    let hold = r.read_varint()?;
    let type_name = r.read_string()?;
    let version = r.read_varint()?;
    let fingerprint = r.read_fingerprint()?;
    let params = r.read_part()?;
    let address = WireAddress {
        kind: r.read_string()?,
        params: r.read_json()?,
    };
    let flags = r.read_byte()?;
    if flags > HOLD_FLAGS_ALL {
        return Err(WireCodecError::invalid_args(
            "invalid_flags",
            format!("unknown hold flags 0x{flags:02x}"),
        ));
    }
    let mut payload = HoldPayload {
        hold,
        type_name,
        version,
        fingerprint,
        params,
        address,
        principal: None,
        incarnation: None,
        chain: None,
        limit: None,
        follows: None,
        rebind: (flags & HOLD_FLAG_REBIND) != 0,
    };
    decode_hold_optionals(flags, &mut payload, r)?;
    Ok(ChordMessage::Hold(Box::new(payload)))
}

fn decode_hold_optionals(flags: u8, payload: &mut HoldPayload, r: &mut BinaryReader<'_>) -> Result<(), WireCodecError> {
    if (flags & HOLD_FLAG_PRINCIPAL) != 0 {
        payload.principal = Some(r.read_json()?);
    }
    if (flags & HOLD_FLAG_INCARNATION) != 0 {
        payload.incarnation = Some(r.read_uuid()?);
    }
    if (flags & HOLD_FLAG_CHAIN) != 0 {
        payload.chain = Some(r.read_list(BinaryReader::read_uuid)?);
    }
    if (flags & HOLD_FLAG_LIMIT) != 0 {
        payload.limit = Some(r.read_varint()?);
    }
    if (flags & HOLD_FLAG_FOLLOWS) != 0 {
        payload.follows = Some(FollowSet {
            members: r.read_varint_list()?,
            n: r.read_varint()?,
        });
    }
    Ok(())
}

fn decode_call(old: bool, r: &mut BinaryReader<'_>) -> Result<ChordMessage, WireCodecError> {
    let call = r.read_varint()?;
    let hold = r.read_varint()?;
    let method = r.read_varint()?;
    let (args, segments) = r.read_payload()?;
    Ok(ChordMessage::Call(CallPayload {
        call,
        hold,
        method,
        args,
        segments,
        old,
    }))
}

fn decode_result(r: &mut BinaryReader<'_>) -> Result<ChordMessage, WireCodecError> {
    let call = r.read_varint()?;
    let (value, segments) = r.read_payload()?;
    Ok(ChordMessage::Result(ResultPayload { call, value, segments }))
}

fn decode_bound_entry(r: &mut BinaryReader<'_>) -> Result<BoundEntry, WireCodecError> {
    let hold = r.read_varint()?;
    let granted = r.read_varint_list()?;
    let members = r.read_list(|rd| {
        Ok(BoundMember {
            member: rd.read_varint()?,
            value: rd.read_part()?,
        })
    })?;
    let flags = r.read_varint()?;
    let failed = r.read_failed_entries(r.checked_count(flags / 2)?)?;
    let follows = if (flags & 1) != 0 { Some(r.read_varint()?) } else { None };
    Ok(BoundEntry {
        hold,
        granted,
        members,
        failed,
        follows,
    })
}

fn decode_state_entry(r: &mut BinaryReader<'_>) -> Result<StateEntry, WireCodecError> {
    let hold = r.read_varint()?;
    let members = r.read_list(|rd| {
        Ok(StateMember {
            member: rd.read_varint()?,
            ops: rd.read_part()?,
        })
    })?;
    let flags = r.read_varint()?;
    let failed = r.read_failed_entries(r.checked_count(flags / 4)?)?;
    let retired = if (flags & 1) != 0 {
        r.read_varint_list()?
    } else {
        Vec::new()
    };
    let fresh = if (flags & 2) != 0 {
        r.read_list(|rd| {
            Ok(FreshMember {
                member: rd.read_varint()?,
                n: rd.read_varint()?,
            })
        })?
    } else {
        Vec::new()
    };
    Ok(StateEntry {
        hold,
        members,
        failed,
        retired,
        fresh,
    })
}

fn decode_event_entry(r: &mut BinaryReader<'_>) -> Result<EventEntry, WireCodecError> {
    Ok(EventEntry {
        hold: r.read_varint()?,
        member: r.read_varint()?,
        at: r.read_varint()?,
        value: r.read_part()?,
    })
}

fn decode_failed(r: &mut BinaryReader<'_>) -> Result<ChordMessage, WireCodecError> {
    let hold = r.read_varint()?;
    let kind_byte = r.read_byte()?;
    let kind = CauseKind::from_byte(kind_byte).ok_or_else(|| {
        WireCodecError::invalid_args(
            "unknown_kind",
            format!("unknown failure cause kind byte 0x{kind_byte:02x}"),
        )
    })?;
    let error: WireError = r.read_json()?;
    let retry_raw = r.read_varint()?;
    let retry_in = if retry_raw == 0 { None } else { Some(retry_raw - 1) };
    Ok(ChordMessage::Failed {
        hold,
        cause: FailureCause { kind, error },
        retry_in,
    })
}
