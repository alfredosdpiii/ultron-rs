//! Themes: built-in dark/light documents, var resolution, truecolor/256-color ANSI palettes,
//! HTML export colors, theme-setting parsing, terminal background detection, and [`resolve_theme`].

pub mod registry;
mod schema;
pub mod styles;

use std::cell::RefCell;
use std::path::Path;

use ultron_json::JsonValue as Value;

pub use schema::{
    ColorValue, ThemeExport, ThemeJson, assert_theme_name_is_valid, validate_theme_json,
};

pub const DARK_JSON: &str = include_str!("dark.json");
pub const LIGHT_JSON: &str = include_str!("light.json");

/// The theme every failed theme load falls back to.
pub const FALLBACK_THEME: &str = "dark";

/// The page and text colors of a theme that leaves them to the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DefaultColors {
    pub page: &'static str,
    pub text: &'static str,
}

pub const DARK_DEFAULTS: DefaultColors = DefaultColors {
    page: "#1e1e1e",
    text: "#e5e5e7",
};
pub const LIGHT_DEFAULTS: DefaultColors = DefaultColors {
    page: "#ffffff",
    text: "#000000",
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorMode {
    Truecolor,
    Ansi256,
}

macro_rules! tokens {
    ($(#[$doc:meta])* $ty:ident { $($variant:ident = $name:literal,)* }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $ty {
            $($variant,)*
        }

        impl $ty {
            pub const ALL: &'static [$ty] = &[$($ty::$variant,)*];

            /// The token's name in a theme document.
            pub fn name(self) -> &'static str {
                match self {
                    $($ty::$variant => $name,)*
                }
            }

            pub fn from_name(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|token| token.name() == name)
            }
        }
    };
}

tokens! {
    /// Foreground tokens, in `ThemeColor` order.
    Fg {
        Accent = "accent",
        Border = "border",
        BorderAccent = "borderAccent",
        BorderMuted = "borderMuted",
        Success = "success",
        Error = "error",
        Warning = "warning",
        Muted = "muted",
        Dim = "dim",
        Text = "text",
        ThinkingText = "thinkingText",

        ScrollbarTrack = "scrollbarTrack",
        ScrollbarThumb = "scrollbarThumb",
        SearchMatchText = "searchMatchText",
        UserMessageText = "userMessageText",
        CustomMessageText = "customMessageText",
        CustomMessageLabel = "customMessageLabel",
        ToolTitle = "toolTitle",
        ToolOutput = "toolOutput",

        MdHeading = "mdHeading",
        MdLink = "mdLink",
        MdLinkUrl = "mdLinkUrl",
        MdCode = "mdCode",
        MdCodeBlock = "mdCodeBlock",
        MdCodeBlockBorder = "mdCodeBlockBorder",
        MdQuote = "mdQuote",
        MdQuoteBorder = "mdQuoteBorder",
        MdHr = "mdHr",
        MdListBullet = "mdListBullet",

        ToolDiffAdded = "toolDiffAdded",
        ToolDiffRemoved = "toolDiffRemoved",
        ToolDiffContext = "toolDiffContext",

        SyntaxComment = "syntaxComment",
        SyntaxKeyword = "syntaxKeyword",
        SyntaxFunction = "syntaxFunction",
        SyntaxVariable = "syntaxVariable",
        SyntaxString = "syntaxString",
        SyntaxNumber = "syntaxNumber",
        SyntaxType = "syntaxType",
        SyntaxOperator = "syntaxOperator",
        SyntaxPunctuation = "syntaxPunctuation",

        ThinkingOff = "thinkingOff",
        ThinkingMinimal = "thinkingMinimal",
        ThinkingLow = "thinkingLow",
        ThinkingMedium = "thinkingMedium",
        ThinkingHigh = "thinkingHigh",
        ThinkingXhigh = "thinkingXhigh",
        ThinkingMax = "thinkingMax",
        BashMode = "bashMode",
    }
}

tokens! {
    /// Background tokens, in `ThemeBg` order.
    Bg {
        SelectedBg = "selectedBg",
        SearchMatchBg = "searchMatchBg",
        UserMessageBg = "userMessageBg",
        CustomMessageBg = "customMessageBg",
        ToolPendingBg = "toolPendingBg",
        ToolSuccessBg = "toolSuccessBg",
        ToolErrorBg = "toolErrorBg",
    }
}

/// Optional tokens a theme document may omit, and the token each falls back to.
const OPTIONAL_TOKENS: [(&str, &str); 5] = [
    ("scrollbarTrack", "muted"),
    ("scrollbarThumb", "text"),
    ("thinkingMax", "thinkingXhigh"),
    ("searchMatchBg", "selectedBg"),
    ("searchMatchText", "text"),
];

fn optional_fallback(key: &str) -> Option<&'static str> {
    OPTIONAL_TOKENS
        .iter()
        .find(|(token, _)| *token == key)
        .map(|(_, fallback)| *fallback)
}

/// A color after var resolution: `""`, a hex string, or a 256-color index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolved {
    Str(String),
    Index(u8),
}

pub fn hex_to_rgb(hex: &str) -> Result<(u8, u8, u8), String> {
    let cleaned = hex.replacen('#', "", 1);
    let invalid = || format!("Invalid hex color: {hex}");
    if cleaned.chars().count() != 6 {
        return Err(invalid());
    }
    let channel = |offset: usize| -> Result<u8, String> {
        let pair: Vec<char> = cleaned.chars().skip(offset).take(2).collect();
        let digits: String = pair.iter().take_while(|ch| ch.is_ascii_hexdigit()).collect();
        u8::from_str_radix(&digits, 16).map_err(|_| invalid())
    };
    let red = channel(0)?;
    let green = channel(2)?;
    let blue = channel(4)?;
    Ok((red, green, blue))
}

const CUBE_VALUES: [i32; 6] = [0, 95, 135, 175, 215, 255];

fn closest(values: impl Iterator<Item = i32>, target: i32) -> usize {
    let mut best = (i32::MAX, 0);
    for (idx, val) in values.enumerate() {
        let dist = (target - val).abs();
        if dist < best.0 {
            best = (dist, idx);
        }
    }
    best.1
}

fn color_distance(left: (i32, i32, i32), right: (i32, i32, i32)) -> f64 {
    let dr = f64::from(left.0 - right.0);
    let dg = f64::from(left.1 - right.1);
    let db = f64::from(left.2 - right.2);
    dr * dr * 0.299 + dg * dg * 0.587 + db * db * 0.114
}

/// Nearest 6x6x6 cube entry, or the grayscale ramp for nearly neutral colors when closer.
pub fn rgb_to_256(red: u8, green: u8, blue: u8) -> u8 {
    let (red, green, blue) = (i32::from(red), i32::from(green), i32::from(blue));
    let ri = closest(CUBE_VALUES.into_iter(), red);
    let gi = closest(CUBE_VALUES.into_iter(), green);
    let bi = closest(CUBE_VALUES.into_iter(), blue);
    let cube = (CUBE_VALUES[ri], CUBE_VALUES[gi], CUBE_VALUES[bi]);
    let cube_dist = color_distance((red, green, blue), cube);

    let luma = 0.299 * f64::from(red) + 0.587 * f64::from(green) + 0.114 * f64::from(blue) + 0.5;
    let gray_idx = closest((0..24).map(|idx| 8 + idx * 10), luma.floor() as i32);
    let gray_val = 8 + gray_idx as i32 * 10;
    let gray_dist = color_distance((red, green, blue), (gray_val, gray_val, gray_val));

    let spread = red.max(green).max(blue) - red.min(green).min(blue);
    if spread < 10 && gray_dist < cube_dist {
        return 232 + gray_idx as u8;
    }
    (16 + 36 * ri + 6 * gi + bi) as u8
}

fn ansi(color: &Resolved, mode: ColorMode, layer: u8) -> Result<String, String> {
    match color {
        Resolved::Str(text) if text.is_empty() => Ok(format!("\x1b[{layer}9m")),
        Resolved::Index(idx) => Ok(format!("\x1b[{layer}8;5;{idx}m")),
        Resolved::Str(text) if text.starts_with('#') => {
            let (red, green, blue) = hex_to_rgb(text)?;
            Ok(match mode {
                ColorMode::Truecolor => format!("\x1b[{layer}8;2;{red};{green};{blue}m"),
                ColorMode::Ansi256 => {
                    format!("\x1b[{layer}8;5;{}m", rgb_to_256(red, green, blue))
                }
            })
        }
        Resolved::Str(text) => Err(format!("Invalid color value: {text}")),
    }
}

pub fn fg_ansi(color: &Resolved, mode: ColorMode) -> Result<String, String> {
    ansi(color, mode, 3)
}

pub fn bg_ansi(color: &Resolved, mode: ColorMode) -> Result<String, String> {
    ansi(color, mode, 4)
}

/// Follow variable names until a hex, `""` or index, rejecting cycles and unknown names.
pub fn resolve_var_refs(
    value: &ColorValue,
    vars: &[(String, ColorValue)],
) -> Result<Resolved, String> {
    let mut visited: Vec<&str> = Vec::new();
    let mut current = value;
    loop {
        let name = match current {
            ColorValue::Index(idx) => return Ok(Resolved::Index(*idx)),
            ColorValue::Str(text) if text.is_empty() || text.starts_with('#') => {
                return Ok(Resolved::Str(text.clone()));
            }
            ColorValue::Str(text) => text.as_str(),
        };
        if visited.contains(&name) {
            return Err(format!("Circular variable reference detected: {name}"));
        }
        let Some((_, next)) = vars.iter().find(|(key, _)| key == name) else {
            return Err(format!("Variable reference not found: {name}"));
        };
        visited.push(name);
        current = next;
    }
}

fn json_color(value: &Value) -> Result<ColorValue, String> {
    match value {
        Value::String(text) => Ok(ColorValue::Str(text.clone())),
        Value::Number(num) if num.as_u64().is_some_and(|idx| idx <= 255) => {
            Ok(ColorValue::Index(num.as_u64().unwrap_or(0) as u8))
        }
        other => Err(format!("Invalid color value: {other}")),
    }
}

/// Every color key in document order, then optional tokens omitted by the document filled from
/// their fallbacks.
pub fn resolve_theme_colors(json: &ThemeJson) -> Result<Vec<(String, Resolved)>, String> {
    let mut entries: Vec<(String, ColorValue)> = Vec::new();
    for (key, val) in &json.colors {
        entries.push((key.clone(), json_color(val)?));
    }
    for (key, fallback) in OPTIONAL_TOKENS {
        if entries.iter().any(|(existing, _)| existing == key) {
            continue;
        }
        let value = entries
            .iter()
            .find(|(existing, _)| existing == fallback)
            .map(|(_, val)| val.clone())
            .ok_or_else(|| format!("Missing theme color: {fallback}"))?;
        entries.push((key.to_string(), value));
    }
    entries
        .into_iter()
        .map(|(key, val)| Ok((key, resolve_var_refs(&val, &json.vars)?)))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Palette {
    mode: ColorMode,
    fg: Vec<String>,
    bg: Vec<String>,
}

/// A resolved palette: one ANSI sequence per foreground and background token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theme {
    pub name: Option<String>,
    pub source_path: Option<String>,
    palette: RefCell<Palette>,
}

impl Theme {
    pub fn new(lookup: &dyn Fn(&str) -> Option<Resolved>, mode: ColorMode) -> Result<Self, String> {
        let get = |key: &str| -> Result<Resolved, String> {
            lookup(key)
                .or_else(|| optional_fallback(key).and_then(lookup))
                .ok_or_else(|| format!("Missing theme color: {key}"))
        };
        let fg = Fg::ALL
            .iter()
            .map(|token| fg_ansi(&get(token.name())?, mode))
            .collect::<Result<_, _>>()?;
        let bg = Bg::ALL
            .iter()
            .map(|token| bg_ansi(&get(token.name())?, mode))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            name: None,
            source_path: None,
            palette: RefCell::new(Palette { mode, fg, bg }),
        })
    }

    /// Take `other`'s colors in place; the name and source path stay this theme's.
    pub fn adopt(&self, other: &Theme) {
        let palette = other.palette.borrow().clone();
        *self.palette.borrow_mut() = palette;
    }

    pub fn fg_ansi(&self, color: Fg) -> String {
        self.palette.borrow().fg[color as usize].clone()
    }

    pub fn bg_ansi(&self, color: Bg) -> String {
        self.palette.borrow().bg[color as usize].clone()
    }

    /// Color `text`, resetting only the foreground.
    pub fn fg(&self, color: Fg, text: &str) -> String {
        format!("{}{text}\x1b[39m", self.palette.borrow().fg[color as usize])
    }

    /// Color the background of `text`, resetting only the background.
    pub fn bg(&self, color: Bg, text: &str) -> String {
        format!("{}{text}\x1b[49m", self.palette.borrow().bg[color as usize])
    }

    pub fn color_mode(&self) -> ColorMode {
        self.palette.borrow().mode
    }

    /// Unknown thinking levels use `thinkingOff`.
    pub fn thinking_border(&self, level: &str, text: &str) -> String {
        let token = match level {
            "minimal" => Fg::ThinkingMinimal,
            "low" => Fg::ThinkingLow,
            "medium" => Fg::ThinkingMedium,
            "high" => Fg::ThinkingHigh,
            "xhigh" => Fg::ThinkingXhigh,
            "max" => Fg::ThinkingMax,
            _ => Fg::ThinkingOff,
        };
        self.fg(token, text)
    }
}

/// Resolve a validated document into a palette.
pub fn create_theme(
    json: &ThemeJson,
    mode: ColorMode,
    source_path: Option<&str>,
) -> Result<Theme, String> {
    let resolved = resolve_theme_colors(json)?;
    let (bgs, fgs): (Vec<_>, Vec<_>) = resolved
        .iter()
        .partition(|(key, _)| Bg::from_name(key).is_some());
    for (_, val) in &fgs {
        fg_ansi(val, mode)?;
    }
    for (_, val) in &bgs {
        bg_ansi(val, mode)?;
    }
    let lookup = |key: &str| {
        resolved
            .iter()
            .find(|(existing, _)| existing == key)
            .map(|(_, val)| val.clone())
    };
    let mut theme = Theme::new(&lookup, mode)?;
    theme.name = Some(json.name.clone());
    theme.source_path = source_path.map(str::to_string);
    Ok(theme)
}

/// Strip a BOM, parse, and validate a theme JSON document.
pub fn parse_theme_json_content(label: &str, content: &str) -> Result<ThemeJson, String> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let json = ultron_json::parse(content)
        .map_err(|err| format!("Failed to parse theme {label}: SyntaxError: {err}"))?;
    validate_theme_json(label, &json)
}

/// The built-in `dark` or `light` document.
pub fn builtin_theme_json(name: &str) -> Option<ThemeJson> {
    let content = match name {
        "dark" => DARK_JSON,
        "light" => LIGHT_JSON,
        _ => return None,
    };
    Some(parse_theme_json_content(name, content).expect("built-in themes are valid"))
}

/// The theme a failed load falls back to.
pub fn fallback_theme(mode: ColorMode) -> Theme {
    let json = builtin_theme_json(FALLBACK_THEME).expect("fallback theme is built in");
    create_theme(&json, mode, None).expect("built-in themes resolve")
}

/// Pick the theme document a `theme` setting names, falling back to [`FALLBACK_THEME`].
pub fn resolve_theme(
    setting: Option<&str>,
    terminal: TerminalTheme,
    custom_dir: &Path,
) -> (String, ThemeJson) {
    let trimmed = setting.filter(|text| !text.trim().is_empty());
    let name = resolve_theme_setting(trimmed, terminal)
        .unwrap_or_else(|| terminal.name().to_string());
    let loaded = load_theme_json(&name, custom_dir)
        .and_then(|json| create_theme(&json, ColorMode::Truecolor, None).map(|_| json));
    match loaded {
        Ok(json) => (name, json),
        Err(_) => (
            FALLBACK_THEME.to_string(),
            builtin_theme_json(FALLBACK_THEME).expect("fallback theme is built in"),
        ),
    }
}

pub fn load_theme_from_path(path: &Path, mode: ColorMode) -> Result<Theme, String> {
    let label = path.display().to_string();
    let content = std::fs::read_to_string(path)
        .map_err(|err| format!("Failed to read theme {label}: {err}"))?;
    let json = parse_theme_json_content(&label, &content)?;
    create_theme(&json, mode, Some(&label))
}

/// Load a built-in theme name or `<custom_themes_dir>/<name>.json`.
pub fn load_theme_json(name: &str, custom_themes_dir: &Path) -> Result<ThemeJson, String> {
    if let Some(json) = builtin_theme_json(name) {
        return Ok(json);
    }
    let path = custom_themes_dir.join(format!("{name}.json"));
    if !path.exists() {
        return Err(format!("Theme not found: {name}"));
    }
    let content = std::fs::read_to_string(&path)
        .map_err(|err| format!("Failed to read theme {name}: {err}"))?;
    parse_theme_json_content(name, &content)
}

/// Convert an ANSI 256-color index into a `#rrggbb` hex string.
pub fn ansi256_to_hex(index: u8) -> String {
    const BASIC: [&str; 16] = [
        "#000000", "#800000", "#008000", "#808000", "#000080", "#800080", "#008080", "#c0c0c0",
        "#808080", "#ff0000", "#00ff00", "#ffff00", "#0000ff", "#ff00ff", "#00ffff", "#ffffff",
    ];
    let index = usize::from(index);
    if index < 16 {
        return BASIC[index].to_string();
    }
    if index < 232 {
        let cube = index - 16;
        let level = |slot: usize| if slot == 0 { 0 } else { 55 + slot * 40 };
        return format!(
            "#{:02x}{:02x}{:02x}",
            level(cube / 36),
            level((cube % 36) / 6),
            level(cube % 6)
        );
    }
    let gray = 8 + (index - 232) * 10;
    format!("#{gray:02x}{gray:02x}{gray:02x}")
}

/// Every resolved color as CSS hex; `""` becomes the default text color of the theme.
pub fn resolved_css_colors(
    json: &ThemeJson,
    theme_name: &str,
) -> Result<Vec<(String, String)>, String> {
    let default_text = if is_light_theme(theme_name) {
        LIGHT_DEFAULTS.text
    } else {
        DARK_DEFAULTS.text
    };
    let to_css = |value: Resolved| match value {
        Resolved::Index(idx) => ansi256_to_hex(idx),
        Resolved::Str(text) if text.is_empty() => default_text.to_string(),
        Resolved::Str(text) => text,
    };
    Ok(resolve_theme_colors(json)?
        .into_iter()
        .map(|(key, val)| (key, to_css(val)))
        .collect())
}

pub fn is_light_theme(theme_name: &str) -> bool {
    theme_name == "light"
}

/// Explicit HTML export colors; unset or `""` entries are `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportColors {
    pub page_bg: Option<String>,
    pub card_bg: Option<String>,
    pub info_bg: Option<String>,
}

fn resolve_export_color(
    value: &Option<ColorValue>,
    vars: &[(String, ColorValue)],
) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let css = match resolve_var_refs(value, vars)? {
        Resolved::Index(idx) => Some(ansi256_to_hex(idx)),
        Resolved::Str(text) if text.is_empty() => None,
        Resolved::Str(text) => Some(text),
    };
    Ok(css)
}

pub fn theme_export_colors(json: &ThemeJson) -> ExportColors {
    let export = &json.export;
    let page = resolve_export_color(&export.page_bg, &json.vars);
    let card = resolve_export_color(&export.card_bg, &json.vars);
    let info = resolve_export_color(&export.info_bg, &json.vars);
    match (page, card, info) {
        (Ok(page_bg), Ok(card_bg), Ok(info_bg)) => ExportColors {
            page_bg,
            card_bg,
            info_bg,
        },
        _ => ExportColors::default(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalTheme {
    Dark,
    Light,
}

impl TerminalTheme {
    pub fn name(self) -> &'static str {
        match self {
            TerminalTheme::Dark => "dark",
            TerminalTheme::Light => "light",
        }
    }

    pub fn defaults(self) -> DefaultColors {
        match self {
            TerminalTheme::Dark => DARK_DEFAULTS,
            TerminalTheme::Light => LIGHT_DEFAULTS,
        }
    }
}

/// `"light/dark"` with exactly one slash and both sides non-empty after trimming.
pub fn parse_auto_theme_setting(setting: Option<&str>) -> Option<(String, String)> {
    let setting = setting.filter(|text| !text.is_empty())?;
    let (light, dark) = setting.split_once('/')?;
    if dark.contains('/') {
        return None;
    }
    let (light, dark) = (light.trim(), dark.trim());
    if light.is_empty() || dark.is_empty() {
        return None;
    }
    Some((light.to_string(), dark.to_string()))
}

/// Pick the side of an automatic setting; a malformed one with a slash is `None`.
pub fn resolve_theme_setting(setting: Option<&str>, terminal: TerminalTheme) -> Option<String> {
    if let Some((light, dark)) = parse_auto_theme_setting(setting) {
        return Some(if terminal == TerminalTheme::Light {
            light
        } else {
            dark
        });
    }
    setting.filter(|text| !text.contains('/')).map(str::to_string)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalThemeDetection {
    pub theme: TerminalTheme,
    /// `"terminal background"`, `"COLORFGBG"`, or `"fallback"`.
    pub source: &'static str,
    pub detail: String,
    /// `"high"` or `"low"`.
    pub confidence: &'static str,
}

fn parse_int(text: &str) -> Option<i64> {
    let trimmed = text.trim_start();
    let (negative, rest) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).take(18).collect();
    let number: i64 = digits.parse().ok()?;
    Some(if negative { -number } else { number })
}

/// WCAG relative luminance of an sRGB color, 0 (black) to 1 (white).
pub fn luminance((red, green, blue): (u8, u8, u8)) -> f64 {
    let linear = |channel: u8| {
        let ratio = f64::from(channel) / 255.0;
        if ratio <= 0.03928 {
            ratio / 12.92
        } else {
            ((ratio + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue)
}

pub fn theme_for_rgb(red: u8, green: u8, blue: u8) -> TerminalTheme {
    if luminance((red, green, blue)) >= 0.5 {
        TerminalTheme::Light
    } else {
        TerminalTheme::Dark
    }
}

/// Detect terminal background from `COLORFGBG`: the last numeric field in `0..=255`.
pub fn detect_terminal_background_from_env(
    color_fg_bg: Option<&str>,
) -> TerminalThemeDetection {
    let bg = color_fg_bg
        .unwrap_or("")
        .split(';')
        .rev()
        .filter_map(parse_int)
        .find(|idx| (0..=255).contains(idx));
    let Some(bg) = bg else {
        return TerminalThemeDetection {
            theme: TerminalTheme::Dark,
            source: "fallback",
            detail: "no terminal background hint found".to_string(),
            confidence: "low",
        };
    };
    let (red, green, blue) = hex_to_rgb(&ansi256_to_hex(bg as u8)).unwrap_or((0, 0, 0));
    TerminalThemeDetection {
        theme: theme_for_rgb(red, green, blue),
        source: "COLORFGBG",
        detail: format!("background color index {bg}"),
        confidence: "high",
    }
}

/// Detect terminal theme from OSC 11 RGB when available, else `COLORFGBG`.
pub fn detect_terminal_background_theme(
    osc11: Option<(u8, u8, u8)>,
    colorfgbg: Option<&str>,
) -> TerminalThemeDetection {
    match osc11 {
        Some((red, green, blue)) => TerminalThemeDetection {
            theme: theme_for_rgb(red, green, blue),
            source: "terminal background",
            detail: format!("OSC 11 background rgb({red}, {green}, {blue})"),
            confidence: "high",
        },
        None => detect_terminal_background_from_env(colorfgbg),
    }
}
