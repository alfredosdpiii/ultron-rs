//! Kitty keyboard protocol negotiation: pushes flags 7, queries them with a DA sentinel,
//! falls back to modifyOtherKeys when unsupported, and pops flags on stop.

use std::time::{Duration, Instant};

/// Push flags 7 (disambiguate, event types, alternate keys), query flags, and send DA sentinel.
pub const KITTY_KEYBOARD_PROTOCOL_QUERY: &str = "\x1b[>7u\x1b[?u\x1b[c";
/// Pop pushed Kitty keyboard protocol flags.
pub const KITTY_KEYBOARD_PROTOCOL_POP: &str = "\x1b[<u";
pub const MODIFY_OTHER_KEYS_ENABLE: &str = "\x1b[>4;2m";
pub const MODIFY_OTHER_KEYS_DISABLE: &str = "\x1b[>4;0m";
pub const RESPONSE_FRAGMENT_TIMEOUT: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NegotiationSequence {
    KittyFlags(u32),
    DeviceAttributes,
}

/// Parse `CSI ? <digits> u` (Kitty flags) or `CSI ? <digits and ;> c` (DA).
pub fn parse_negotiation_sequence(sequence: &str) -> Option<NegotiationSequence> {
    let body = sequence.strip_prefix("\x1b[?")?;
    if let Some(digits) = body.strip_suffix('u')
        && !digits.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        let fallback = if digits.bytes().all(|byte| byte == b'0') {
            0
        } else {
            u32::MAX
        };
        return Some(NegotiationSequence::KittyFlags(
            digits.parse().unwrap_or(fallback),
        ));
    }
    let params = body.strip_suffix('c')?;
    params
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b';')
        .then_some(NegotiationSequence::DeviceAttributes)
}

fn is_negotiation_prefix(sequence: &str) -> bool {
    sequence == "\x1b["
        || sequence
            .strip_prefix("\x1b[?")
            .is_some_and(|rest| rest.bytes().all(|byte| byte.is_ascii_digit() || byte == b';'))
}

/// Outcome of processing one input sequence through [`KeyboardProtocol`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Negotiated {
    /// Input sequences for UI components, in order.
    pub forward: Vec<String>,
    /// Bytes to write back to the terminal.
    pub write: String,
    /// True when the Kitty keyboard protocol transitioned to active.
    pub kitty_activated: bool,
}

/// Per-terminal keyboard protocol negotiation state.
#[derive(Clone, Debug, Default)]
pub struct KeyboardProtocol {
    pushed: bool,
    kitty_active: bool,
    modify_other_keys_active: bool,
    buffer: String,
    flush_at: Option<Instant>,
}

impl KeyboardProtocol {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes to write when the terminal starts to probe Kitty keyboard protocol support.
    pub fn query(&mut self) -> &'static str {
        self.pushed = true;
        self.clear_buffer();
        KITTY_KEYBOARD_PROTOCOL_QUERY
    }

    pub fn kitty_active(&self) -> bool {
        self.kitty_active
    }

    pub fn modify_other_keys_active(&self) -> bool {
        self.modify_other_keys_active
    }

    /// Consume one input sequence from the stdin buffer at `now`.
    pub fn input(&mut self, sequence: &str, now: Instant) -> Negotiated {
        let mut out = Negotiated::default();
        if !self.buffer.is_empty() {
            let buffered = format!("{}{sequence}", self.buffer);
            if let Some(reply) = parse_negotiation_sequence(&buffered) {
                self.clear_buffer();
                self.handle(reply, &mut out);
                return out;
            }
            if is_negotiation_prefix(&buffered) {
                self.hold(buffered, now);
                return out;
            }
            out.forward.push(std::mem::take(&mut self.buffer));
            self.flush_at = None;
        }
        if let Some(reply) = parse_negotiation_sequence(sequence) {
            self.handle(reply, &mut out);
        } else if is_negotiation_prefix(sequence) {
            self.hold(sequence.to_string(), now);
        } else {
            out.forward.push(sequence.to_string());
        }
        out
    }

    /// Deadline when a held partial fragment will be replayed as input.
    pub fn flush_deadline(&self) -> Option<Instant> {
        self.flush_at
    }

    /// Replay any held fragment whose timeout has expired.
    pub fn poll(&mut self, now: Instant) -> Option<String> {
        let at = self.flush_at?;
        if now < at {
            return None;
        }
        self.flush_at = None;
        Some(std::mem::take(&mut self.buffer)).filter(|buf| !buf.is_empty())
    }

    /// Escape sequences to pop Kitty flags and reset modifyOtherKeys on shutdown.
    pub fn stop(&mut self) -> String {
        let mut out = String::new();
        let pop = self.pushed || self.kitty_active;
        self.clear_buffer();
        if pop {
            out.push_str(KITTY_KEYBOARD_PROTOCOL_POP);
            self.pushed = false;
            self.kitty_active = false;
        }
        out.push_str(&self.disable_modify_other_keys());
        out
    }

    fn hold(&mut self, buffered: String, now: Instant) {
        self.buffer = buffered;
        self.flush_at = Some(now + RESPONSE_FRAGMENT_TIMEOUT);
    }

    fn clear_buffer(&mut self) {
        self.buffer.clear();
        self.flush_at = None;
    }

    fn handle(&mut self, reply: NegotiationSequence, out: &mut Negotiated) {
        self.clear_buffer();
        match reply {
            NegotiationSequence::KittyFlags(flags) if flags != 0 => {
                out.write.push_str(&self.disable_modify_other_keys());
                if !self.kitty_active {
                    self.kitty_active = true;
                    out.kitty_activated = true;
                }
            }
            NegotiationSequence::KittyFlags(_) => {
                out.write.push_str(&self.enable_modify_other_keys());
            }
            NegotiationSequence::DeviceAttributes => {
                if !self.kitty_active {
                    out.write.push_str(&self.enable_modify_other_keys());
                }
            }
        }
    }

    fn enable_modify_other_keys(&mut self) -> String {
        if self.kitty_active || self.modify_other_keys_active {
            return String::new();
        }
        self.modify_other_keys_active = true;
        MODIFY_OTHER_KEYS_ENABLE.into()
    }

    fn disable_modify_other_keys(&mut self) -> String {
        if !self.modify_other_keys_active {
            return String::new();
        }
        self.modify_other_keys_active = false;
        MODIFY_OTHER_KEYS_DISABLE.into()
    }
}
