//! Terminal background color probing via OSC 11: query constant, reply parser, and
//! sans-IO reader extracting split or complete OSC 11 replies from the input stream.

/// `ESC ] 11 ; ? BEL`: asks the terminal for its default background color.
pub const OSC11_BACKGROUND_QUERY: &str = "\x1b]11;?\x07";

const PREFIX: &str = "\x1b]11;";
/// Longest color body a split reply may grow to while held (real replies are under 30 bytes).
const MAX_HELD_BODY: usize = 64;

/// Extract the body of `\x1b]11;<body...>(BEL | ST)`.
fn response_body(data: &str) -> Option<&str> {
    let rest = data.strip_prefix(PREFIX)?;
    let end = rest.find(['\x07', '\x1b'])?;
    matches!(&rest[end..], "\x07" | "\x1b\\").then_some(&rest[..end])
}

pub fn is_osc11_background_color_response(data: &str) -> bool {
    response_body(data).is_some()
}

/// Scale hex digits from `0..=(16^n - 1)` to `0..=255`, rounded.
fn hex_channel(channel: &str) -> Option<u8> {
    if channel.is_empty() || !channel.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let value = channel.chars().fold(0.0_f64, |acc, ch| {
        acc * 16.0 + f64::from(ch.to_digit(16).unwrap_or(0))
    });
    let max = 16_f64.powi(channel.len() as i32) - 1.0;
    Some((value / max * 255.0).round() as u8)
}

fn parse_hash_color(hex: &str) -> Option<(u8, u8, u8)> {
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let width = match hex.len() {
        6 => 2,
        12 => 4,
        _ => return None,
    };
    let red = hex_channel(&hex[..width])?;
    let green = hex_channel(&hex[width..2 * width])?;
    let blue = hex_channel(&hex[2 * width..3 * width])?;
    Some((red, green, blue))
}

fn strip_prefix_ignore_ascii_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    value
        .get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &value[prefix.len()..])
}

fn parse_rgb_slash_color(value: &str) -> Option<(u8, u8, u8)> {
    let rgb = strip_prefix_ignore_ascii_case(value, "rgba:")
        .or_else(|| strip_prefix_ignore_ascii_case(value, "rgb:"))
        .unwrap_or(value);
    let mut parts = rgb.split('/');
    let red = hex_channel(parts.next()?)?;
    let green = hex_channel(parts.next()?)?;
    let blue = hex_channel(parts.next()?)?;
    Some((red, green, blue))
}

/// Parse an OSC 11 background color reply into `(r, g, b)`.
pub fn parse_osc11_background_color(data: &str) -> Option<(u8, u8, u8)> {
    let value = response_body(data)?.trim();
    if let Some(hex) = value.strip_prefix('#') {
        return parse_hash_color(hex);
    }
    parse_rgb_slash_color(value)
}

/// True when `data` can still grow into a valid OSC 11 reply.
fn is_response_prefix(data: &str) -> bool {
    if data.len() <= PREFIX.len() {
        return data.len() >= 2 && PREFIX.starts_with(data);
    }
    let Some(rest) = data.strip_prefix(PREFIX) else {
        return false;
    };
    let body = rest.strip_suffix('\x1b').unwrap_or(rest);
    body.len() <= MAX_HELD_BODY && body.bytes().all(|byte| (b' '..=b'~').contains(&byte))
}

/// Classification result of one input sequence fed to [`Osc11Reader`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Osc11Read {
    /// A complete reply arrived: its parsed color, or `None` when unparseable.
    pub reply: Option<Option<(u8, u8, u8)>>,
    /// Input sequences to forward to UI components, in order.
    pub forward: Vec<String>,
}

/// Filters OSC 11 replies out of the terminal input stream, reassembling split fragments
/// while a query is outstanding.
#[derive(Debug, Default)]
pub struct Osc11Reader {
    held: String,
}

impl Osc11Reader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Currently buffered fragment of a split reply, if any.
    pub fn held(&self) -> &str {
        &self.held
    }

    /// Consume one input sequence; `expecting` indicates an outstanding OSC 11 query.
    pub fn input(&mut self, data: &str, expecting: bool) -> Osc11Read {
        let mut read = Osc11Read::default();
        if !self.held.is_empty() {
            let joined = format!("{}{data}", self.held);
            if is_osc11_background_color_response(&joined) {
                self.held.clear();
                read.reply = Some(parse_osc11_background_color(&joined));
                return read;
            }
            if expecting && is_response_prefix(&joined) {
                self.held = joined;
                return read;
            }
            let released = std::mem::take(&mut self.held);
            if released.len() < PREFIX.len() {
                read.forward.push(released);
            }
        }
        if is_osc11_background_color_response(data) {
            read.reply = Some(parse_osc11_background_color(data));
        } else if expecting && is_response_prefix(data) {
            self.held = data.to_string();
        } else {
            read.forward.push(data.to_string());
        }
        read
    }
}
