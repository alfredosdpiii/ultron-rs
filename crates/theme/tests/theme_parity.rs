//! Differential parity of `ultron-theme` against `fixtures/theme-parity.json`.

use std::path::Path;
use std::rc::Rc;

use theme::*;
use ultron_json::{JsonMap, JsonValue as Value, json_object, parse};

fn fixture() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/theme-parity.json");
    parse(&std::fs::read_to_string(path).expect("fixture")).expect("json")
}

fn str_val(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&Value::Null)
}

fn mode(value: &Value) -> ColorMode {
    if str_val(value) == "truecolor" {
        ColorMode::Truecolor
    } else {
        ColorMode::Ansi256
    }
}

fn theme_name(terminal: TerminalTheme) -> &'static str {
    match terminal {
        TerminalTheme::Dark => "dark",
        TerminalTheme::Light => "light",
    }
}

fn builtin_theme_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

#[test]
fn validation_errors_match_typebox() {
    let fx = fixture();
    let cases = field(&fx, "validation").as_array().expect("cases");
    assert!(cases.len() >= 29);
    for case in cases {
        let got = validate_theme_json(str_val(field(case, "id")), field(case, "doc")).err();
        assert_eq!(got.as_deref(), field(case, "error").as_str(), "case {}", field(case, "id"));
    }
}

#[test]
fn validation_caps_errors_at_eight() {
    let mut doc = parse(theme::DARK_JSON).expect("dark");
    doc.as_object_mut()
        .unwrap()
        .insert("vars".into(), json_object!("a" => true, "b" => true, "c" => true));
    let err = validate_theme_json("x", &doc).expect_err("invalid");
    let expected_cap = [
        "  - /vars/a: must be string",
        "  - /vars/a: must be integer",
        "  - /vars/a: must match a schema in anyOf",
        "  - /vars/b: must be string",
        "  - /vars/b: must be integer",
        "  - /vars/b: must match a schema in anyOf",
        "  - /vars/c: must be string",
        "  - /vars/c: must be integer",
    ]
    .join("\n");
    assert_eq!(err.split("Other errors:\n").nth(1), Some(expected_cap.as_str()));

    doc.as_object_mut()
        .unwrap()
        .insert("vars".into(), Value::Object(JsonMap::new()));
    doc.get_mut("colors")
        .unwrap()
        .as_object_mut()
        .unwrap()
        .insert("accent".into(), Value::from(300.5));
    let err = validate_theme_json("x", &doc).expect_err("invalid");
    let expected_float = [
        "  - /colors/accent: must be string",
        "  - /colors/accent: must be integer",
        "  - /colors/accent: must be <= 255",
        "  - /colors/accent: must match a schema in anyOf",
    ]
    .join("\n");
    assert_eq!(err.split("Other errors:\n").nth(1), Some(expected_float.as_str()));
}

fn check_palette(theme: &Theme, palette: &Value) {
    let ctx = format!("{} {}", field(palette, "name"), field(palette, "mode"));
    assert_eq!(theme.name.as_deref(), field(palette, "themeName").as_str(), "{ctx}");
    for (key, val) in field(palette, "fg").as_object().expect("fg") {
        let token = Fg::from_name(key).expect("fg token");
        assert_eq!(theme.fg_ansi(token), str_val(val), "{ctx} fg {key}");
    }
    for (key, val) in field(palette, "bg").as_object().expect("bg") {
        let token = Bg::from_name(key).expect("bg token");
        assert_eq!(theme.bg_ansi(token), str_val(val), "{ctx} bg {key}");
    }
    assert_eq!(theme.fg(Fg::Accent, "hi"), str_val(field(palette, "sampleFg")), "{ctx}");
    assert_eq!(theme.bg(Bg::SelectedBg, "hi"), str_val(field(palette, "sampleBg")), "{ctx}");
    let levels = ["off", "minimal", "low", "medium", "high", "xhigh", "max", "bogus"];
    let thinking = field(palette, "thinking").as_array().expect("thinking");
    for (level, want) in levels.iter().zip(thinking) {
        assert_eq!(theme.thinking_border(level, "x"), str_val(want), "{ctx} thinking {level}");
    }
    assert_eq!(theme.fg(Fg::BashMode, "x"), str_val(field(palette, "bash")), "{ctx}");
    assert_eq!(theme.color_mode(), mode(field(palette, "mode")));
}

#[test]
fn builtin_palettes_match_fixture() {
    let fx = fixture();
    let mut seen = 0;
    for palette in field(&fx, "palettes").as_array().expect("palettes") {
        let name = str_val(field(palette, "name"));
        if name != "dark" && name != "light" {
            continue;
        }
        let path = builtin_theme_dir().join(format!("{name}.json"));
        let color_mode = mode(field(palette, "mode"));
        let from_file = load_theme_from_path(&path, color_mode).expect("load");
        check_palette(&from_file, palette);
        let embedded =
            create_theme(&builtin_theme_json(name).expect("builtin"), color_mode, None)
                .expect("theme");
        assert_eq!(from_file.name.as_deref(), embedded.name.as_deref());
        check_palette(&embedded, palette);
        seen += 1;
    }
    assert_eq!(seen, 4);
}

fn custom_docs() -> Vec<(&'static str, Value)> {
    let mut custom = parse(theme::DARK_JSON).expect("dark");
    let colors = custom.get_mut("colors").unwrap().as_object_mut().unwrap();
    for key in [
        "thinkingMax",
        "searchMatchBg",
        "searchMatchText",
        "scrollbarTrack",
        "scrollbarThumb",
    ] {
        colors.remove(key);
    }
    for (key, val) in [
        ("accent", Value::from(39)),
        ("border", Value::from(0)),
        ("text", Value::from("")),
        ("muted", Value::from(244)),
        ("selectedBg", Value::from(17)),
        ("toolErrorBg", Value::from("")),
        ("dim", Value::from("#ABCDEF")),
        ("warning", Value::from("deep")),
    ] {
        colors.insert(key.into(), val);
    }
    custom.as_object_mut().unwrap().insert("name".into(), "custom".into());
    let vars = custom.get_mut("vars").unwrap().as_object_mut().unwrap();
    vars.insert("deep".into(), "deeper".into());
    vars.insert("deeper".into(), Value::from(208));
    vars.insert("page".into(), Value::from(16));
    let export = json_object!("pageBg" => "page", "cardBg" => "", "infoBg" => "#123456");
    custom.as_object_mut().unwrap().insert("export".into(), export);

    let mut plain = parse(theme::LIGHT_JSON).expect("light");
    let plain_obj = plain.as_object_mut().unwrap();
    plain_obj.remove("export");
    plain_obj.insert("name".into(), "plain".into());
    vec![("custom", custom), ("plain", plain)]
}

#[test]
fn custom_palettes_match_fixture() {
    let fx = fixture();
    let docs = custom_docs();
    let mut seen = 0;
    for palette in field(&fx, "palettes").as_array().expect("palettes") {
        let target = str_val(field(palette, "name"));
        let Some((_, doc)) = docs.iter().find(|(name, _)| *name == target) else {
            continue;
        };
        let json = validate_theme_json("x", doc).expect("valid");
        let built = create_theme(&json, mode(field(palette, "mode")), None).expect("theme");
        check_palette(&built, palette);
        seen += 1;
    }
    assert_eq!(seen, 4);
}

#[test]
fn export_and_css_colors_match_fixture() {
    let fx = fixture();
    let dir = tempfile_dir();
    for (name, doc) in custom_docs() {
        std::fs::write(dir.join(format!("{name}.json")), doc.to_string()).expect("write");
    }
    for entry in field(&fx, "exports").as_array().expect("exports") {
        let name = str_val(field(entry, "name"));
        assert_eq!(is_light_theme(name), field(entry, "isLight").as_bool().expect("bool"));
        let json = match load_theme_json(name, &dir) {
            Ok(json) => json,
            Err(err) => {
                assert_eq!(err, str_val(field(field(entry, "css"), "error")), "{name}");
                assert_eq!(field(entry, "exportColors"), &Value::Object(JsonMap::new()));
                continue;
            }
        };
        let css = resolved_css_colors(&json, name).expect("css");
        let want = field(entry, "css").as_object().expect("css");
        assert_eq!(css.len(), want.len(), "{name}");
        for (key, val) in &css {
            assert_eq!(want.get(key).and_then(Value::as_str), Some(val.as_str()), "{name} {key}");
        }
        let got = theme_export_colors(&json);
        let expected_export = field(entry, "exportColors");
        assert_eq!(got.page_bg.as_deref(), field(expected_export, "pageBg").as_str(), "{name}");
        assert_eq!(got.card_bg.as_deref(), field(expected_export, "cardBg").as_str(), "{name}");
        assert_eq!(got.info_bg.as_deref(), field(expected_export, "infoBg").as_str(), "{name}");
    }
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

fn tempfile_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ultron-theme-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

#[test]
fn resolution_errors_match_fixture() {
    let fx = fixture();
    for case in field(&fx, "loadErrors").as_array().expect("cases") {
        let json = validate_theme_json("x", field(case, "doc")).expect("valid");
        let got = create_theme(&json, mode(field(case, "mode")), None).err();
        assert_eq!(
            got.as_deref(),
            field(case, "error").as_str(),
            "{} {}",
            field(case, "id"),
            field(case, "mode")
        );
    }
}

#[test]
fn bom_and_parse_errors_match_fixture() {
    let fx = fixture();
    let bom = format!(
        "\u{feff}{}",
        theme::DARK_JSON.replace("\"name\": \"dark\"", "\"name\": \"bom\"")
    );
    assert_eq!(
        parse_theme_json_content("p", &bom).map(|json| json.name).as_deref(),
        Ok(str_val(field(&fx, "bomName")))
    );
    let err = parse_theme_json_content("<path>", "{ nope").expect_err("broken");
    let want = str_val(field(&fx, "parseError"));
    let prefix = "Failed to parse theme <path>: SyntaxError: ";
    assert!(want.starts_with(prefix) && err.starts_with(prefix), "{err}");
}

#[test]
fn color_256_conversion_matches_fixture() {
    let fx = fixture();
    let cases = field(&fx, "to256").as_array().expect("cases");
    assert!(cases.len() > 90);
    for case in cases {
        let hex = str_val(field(case, "hex"));
        let lookup = |_: &str| Some(theme::Resolved::Str(hex.to_string()));
        let built = Theme::new(&lookup, ColorMode::Ansi256).expect("theme");
        assert_eq!(built.fg_ansi(Fg::Accent), str_val(field(case, "fg")), "{hex}");
        assert_eq!(built.bg_ansi(Bg::SelectedBg), str_val(field(case, "bg")), "{hex}");
    }
}

#[test]
fn ansi256_to_hex_vectors() {
    assert_eq!(ansi256_to_hex(9), "#ff0000");
    assert_eq!(ansi256_to_hex(16), "#000000");
    assert_eq!(ansi256_to_hex(17), "#00005f");
    assert_eq!(ansi256_to_hex(208), "#ff8700");
    assert_eq!(ansi256_to_hex(231), "#ffffff");
    assert_eq!(ansi256_to_hex(232), "#080808");
    assert_eq!(ansi256_to_hex(255), "#eeeeee");
}

#[test]
fn terminal_detection_matches_fixture() {
    let fx = fixture();
    for case in field(&fx, "colorfgbg").as_array().expect("cases") {
        let raw = str_val(field(case, "value"));
        let input = if raw.is_empty() { None } else { Some(raw) };
        let det = detect_terminal_background_from_env(input);
        let want = field(case, "detection");
        assert_eq!(theme_name(det.theme), str_val(field(want, "theme")), "{raw}");
        assert_eq!(det.source, str_val(field(want, "source")), "{raw}");
        assert_eq!(det.detail, str_val(field(want, "detail")), "{raw}");
        assert_eq!(det.confidence, str_val(field(want, "confidence")), "{raw}");
    }

    for case in field(&fx, "rgbThemes").as_array().expect("cases") {
        let rgb: Vec<u8> = field(case, "rgb")
            .as_array()
            .expect("rgb")
            .iter()
            .map(|num| num.as_u64().expect("u8") as u8)
            .collect();
        let got = theme_name(theme_for_rgb(rgb[0], rgb[1], rgb[2]));
        assert_eq!(got, str_val(field(case, "theme")), "{rgb:?}");
    }
    let osc = detect_terminal_background_theme(Some((250, 250, 250)), Some("15;0"));
    assert_eq!(
        (osc.theme, osc.source, osc.detail.as_str()),
        (
            TerminalTheme::Light,
            "terminal background",
            "OSC 11 background rgb(250, 250, 250)"
        )
    );
    assert_eq!(detect_terminal_background_theme(None, Some("15;0")).source, "COLORFGBG");
}

#[test]
fn settings_resolution_matches_fixture() {
    let fx = fixture();
    for case in field(&fx, "settings").as_array().expect("cases") {
        let setting = field(case, "setting").as_str();
        let auto = parse_auto_theme_setting(setting);
        let want = field(case, "auto").as_object().map(|obj| {
            let light = str_val(obj.get("lightTheme").unwrap()).to_string();
            let dark = str_val(obj.get("darkTheme").unwrap()).to_string();
            (light, dark)
        });
        assert_eq!(auto, want, "{setting:?}");
        assert_eq!(
            resolve_theme_setting(setting, TerminalTheme::Light).as_deref(),
            field(case, "light").as_str(),
            "{setting:?}"
        );
        assert_eq!(
            resolve_theme_setting(setting, TerminalTheme::Dark).as_deref(),
            field(case, "dark").as_str(),
            "{setting:?}"
        );
    }
    assert_eq!(
        assert_theme_name_is_valid("a/b").err().as_deref(),
        field(&fx, "registerSlash").as_str()
    );
    assert_eq!(assert_theme_name_is_valid("ab"), Ok(()));
}

#[test]
fn constructor_fills_optional_tokens() {
    let fx = fixture();
    let case = field(&fx, "ctorFallbacks");
    let lookup = |key: &str| {
        let val = field(case, "inputFg")
            .get(key)
            .or_else(|| field(case, "inputBg").get(key))?;
        Some(theme::Resolved::Index(val.as_u64().expect("index") as u8))
    };
    let built = Theme::new(&lookup, ColorMode::Ansi256).expect("theme");
    for (key, val) in field(case, "fg").as_object().expect("fg") {
        assert_eq!(built.fg_ansi(Fg::from_name(key).expect("fg")), str_val(val), "fg {key}");
    }
    for (key, val) in field(case, "bg").as_object().expect("bg") {
        assert_eq!(built.bg_ansi(Bg::from_name(key).expect("bg")), str_val(val), "bg {key}");
    }
    assert_eq!((Fg::from_name("nope"), Bg::from_name("nope")), (None, None));
}

#[test]
fn adopt_recolors_every_holder() {
    let dark_json = builtin_theme_json("dark").unwrap();
    let light_json = builtin_theme_json("light").unwrap();
    let dark = Rc::new(create_theme(&dark_json, ColorMode::Truecolor, None).unwrap());
    let light = create_theme(&light_json, ColorMode::Truecolor, None).unwrap();
    let held = Rc::clone(&dark);
    let before = held.fg(Fg::Accent, "x");
    dark.adopt(&light);
    assert_eq!(held.fg(Fg::Accent, "x"), light.fg(Fg::Accent, "x"));
    assert_ne!(held.fg(Fg::Accent, "x"), before);
    assert_eq!(held.thinking_border("high", "x"), light.thinking_border("high", "x"));
    assert_eq!(held.name.as_deref(), Some("dark"));
}
