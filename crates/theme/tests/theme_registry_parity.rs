//! Differential parity of `ThemeRegistry` against `fixtures/theme-registry-parity.json`.

use std::path::Path;

use theme::registry::ThemeRegistry;
use theme::{ColorMode, load_theme_from_path};
use ultron_json::{JsonValue as Value, json_object, parse};

fn accent(theme: Option<&theme::Theme>) -> Value {
    theme.map_or(Value::Null, |built| Value::from(built.fg(theme::Fg::Accent, "x")))
}

fn trim_syntax_error_detail(step: &mut Value) {
    let Some(err_slot) = step
        .get_mut("result")
        .and_then(|res| res.get_mut("error"))
    else {
        return;
    };
    if let Some(text) = err_slot.as_str()
        && let Some(pos) = text.find("SyntaxError:")
    {
        *err_slot = Value::from(&text[..pos]);
    }
}

fn list_entry(info: theme::registry::ThemeInfo, custom_prefix: &str) -> Value {
    let path = match info.path.as_deref() {
        Some(path) => Some(path.replace(custom_prefix, "<custom>")),
        None if ["dark", "light"].contains(&info.name.as_str()) => {
            Some(format!("<builtin>/{}.json", info.name))
        }
        None => None,
    };
    json_object!("name" => info.name, "path" => path)
}

fn replay_step(reg: &mut ThemeRegistry, custom: &Path, step: &Value) -> Value {
    let custom_prefix = custom.display().to_string();
    let norm = |text: &str| text.replace(&custom_prefix, "<custom>");
    let op = step.get("op").and_then(Value::as_str).expect("op");
    let arg = step.get("arg").and_then(Value::as_str).unwrap_or("");
    match op {
        "list" => {
            let list: Vec<Value> = reg
                .available_themes_with_paths()
                .into_iter()
                .map(|info| list_entry(info, &custom_prefix))
                .collect();
            json_object!("op" => "list", "result" => list)
        }
        "init" | "set" => {
            let result = if op == "init" {
                let _ = reg.set_theme(arg);
                Value::Null
            } else {
                match reg.set_theme(arg) {
                    Ok(()) => json_object!("success" => true, "error" => Value::Null),
                    Err(err) => json_object!("success" => false, "error" => norm(&err)),
                }
            };
            let current = reg.current();
            let current_obj = json_object!(
                "name" => current.and_then(|built| built.name.clone()),
                "accent" => accent(current),
            );
            json_object!("op" => op, "arg" => arg, "result" => result, "current" => current_obj)
        }
        "byName" => {
            let loaded = reg.load_theme(arg).ok();
            json_object!("op" => "byName", "arg" => arg, "result" => accent(loaded.as_ref()))
        }
        "registerInvalid" => {
            let mut zed = load_theme_from_path(&custom.join("Zed.json"), ColorMode::Truecolor)
                .expect("Zed");
            zed.name = Some("a/b".into());
            let err = reg.set_registered_themes(vec![zed]).err();
            json_object!("op" => "registerInvalid", "result" => err)
        }
        other => panic!("unknown op {other}"),
    }
}

#[test]
fn registry_matches_fixture() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/theme-registry-parity.json");
    let fx = parse(&std::fs::read_to_string(path).expect("fixture")).expect("json");
    let root = std::env::temp_dir().join(format!("ultron-theme-registry-{}", std::process::id()));
    let custom = root.join("themes");
    std::fs::create_dir_all(&custom).expect("mkdir");
    for (file, content) in fx.get("files").and_then(Value::as_object).expect("files") {
        std::fs::write(custom.join(file), content.as_str().expect("content")).expect("write");
    }

    let mut reg = ThemeRegistry::new(custom.clone(), ColorMode::Truecolor);
    for step in fx.get("steps").and_then(Value::as_array).expect("steps") {
        let op = step.get("op").and_then(Value::as_str).expect("op");
        if op == "instance" {
            continue;
        }
        let arg = step.get("arg").and_then(Value::as_str).unwrap_or("");
        let mut got = replay_step(&mut reg, &custom, step);
        let mut want = step.clone();
        if let Some(obj) = want.as_object_mut() {
            obj.remove("changes");
        }
        trim_syntax_error_detail(&mut want);
        trim_syntax_error_detail(&mut got);
        assert_eq!(got, want, "step {step}");

        let failed_reg = op == "set"
            && arg == "reg"
            && step
                .get("result")
                .and_then(|res| res.get("success"))
                .and_then(Value::as_bool)
                == Some(false);
        if failed_reg {
            let loaded = load_theme_from_path(&custom.join("reg-source.json"), ColorMode::Truecolor)
                .expect("reg");
            reg.set_registered_themes(vec![loaded]).expect("register");
        }
    }
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn registry_lists_names_in_locale_order() {
    let root = std::env::temp_dir().join(format!("ultron-theme-order-{}", std::process::id()));
    let custom = root.join("themes");
    std::fs::create_dir_all(&custom).expect("mkdir");
    for name in ["f", "a1", "é", "a-b", "a_b"] {
        let json = theme::DARK_JSON.replacen("\"name\": \"dark\"", &format!("\"name\": \"{name}\""), 1);
        std::fs::write(custom.join(format!("{name}.json")), json).expect("write");
    }
    let reg = ThemeRegistry::new(custom, ColorMode::Truecolor);
    let names: Vec<String> = reg
        .available_themes_with_paths()
        .into_iter()
        .map(|info| info.name)
        .filter(|name| name != "dark" && name != "light")
        .collect();
    assert_eq!(names, ["a_b", "a-b", "a1", "é", "f"]);
    std::fs::remove_dir_all(&root).ok();
}
