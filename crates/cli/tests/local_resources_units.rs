//! Local resource resolution and the helpers it and the self-update use, against answers recorded from TypeScript by
//! crates/cli/fixtures/packages.mjs (`units`): node-semver's `valid` and `gt`, minimatch, `ignore`, and
//! DefaultPackageManager.resolve() over directory trees. Pi packages are not supported by ultron-rs: the settings
//! `packages` of the recorded trees are ignored, so the local resolution is compared with TypeScript's top-level
//! resources (a package resource ranks after every top-level one, so leaving them out changes nothing else).

use crate::json_ext::JsonExt;
use model_scope::glob;
use resources::ignore::Ignore;
use ultron_json::JsonValue as Value;
use session_core::local_resources::{LocalResources, RESOURCE_TYPES};
use std::collections::HashMap;
use std::sync::Arc;

fn fixture() -> Value {
    ultron_json::from_json_str(include_str!("../fixtures/packages.json")).expect("fixture parses")
}

#[test]
fn cli_local_resources_semver_matches_node_semver() {
    let f = fixture();
    let s = f.at("units").at("semver").as_value();
    let mut diffs = Vec::new();
    for c in s.at("valid").as_array().unwrap() {
        let got = cli::semver::valid(c.idx(0).as_str().unwrap());
        if got.as_deref() != c.idx(1).as_str() {
            diffs.push(format!("valid {c}: {got:?}"));
        }
    }
    for c in s.at("gt").as_array().unwrap() {
        let got = cli::semver::compare(c.idx(0).as_str().unwrap(), c.idx(1).as_str().unwrap())
            .map(|o| o == std::cmp::Ordering::Greater);
        if got.map(Value::Bool).as_ref() != Some(c.idx(2).as_value()) {
            diffs.push(format!("gt {c}: {got:?}"));
        }
    }
    assert!(diffs.is_empty(), "{}", diffs.join("\n"));
}

#[test]
fn cli_local_resources_minimatch_matches_typescript() {
    let mut diffs = Vec::new();
    for c in fixture().at("units").at("minimatch").as_array().unwrap() {
        let got = glob::minimatch(c.idx(0).as_str().unwrap(), c.idx(1).as_str().unwrap(), false);
        if json!(got) != c.idx(2) {
            diffs.push(format!("{c}: {got}"));
        }
    }
    assert!(diffs.is_empty(), "{}", diffs.join("\n"));
}

#[test]
fn cli_local_resources_ignore_rules_match_the_ignore_package() {
    let f = fixture();
    let paths: Vec<&str> = f.at("units").at("ignore").at("paths")
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    let mut diffs = Vec::new();
    for c in f.at("units").at("ignore").at("cases").as_array().unwrap() {
        let rules: Vec<&str> = c.idx(0).as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect();
        let mut ig = Ignore::new();
        ig.add(&rules);
        for (path, want) in paths.iter().zip(c.idx(1).as_array().unwrap()) {
            if json!(ig.ignores(path)) != *want {
                diffs.push(format!("{rules:?} {path}: ts {want}"));
            }
        }
    }
    assert!(diffs.is_empty(), "{}", diffs.join("\n"));
}

#[test]
fn cli_local_resources_resolve_matches_typescript_top_level_resources() {
    let mut diffs = Vec::new();
    let mut compared = 0;
    for case in fixture().at("units").at("resolve").as_array().unwrap() {
        let tmp = crate::test_temp::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let tmp_text = root.display().to_string();
        for d in ["agent", "work", "home"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for (rel, text) in case.at("files").as_object().unwrap() {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text.as_str().unwrap()).unwrap();
        }
        let global = if case.at("global").is_null() {
            json!({})
        } else {
            case.at("global").clone()
        };
        std::fs::write(root.join("agent/settings.json"), global.to_string()).unwrap();
        if !case.at("project").is_null() {
            std::fs::create_dir_all(root.join("work/.pi")).unwrap();
            std::fs::write(root.join("work/.pi/settings.json"), case.at("project").to_string()).unwrap();
        }
        let vars: HashMap<String, String> = [
            (config::env::OFFLINE_ENV, "1".to_string()),
            (config::paths::ENV_AGENT_DIR, root.join("agent").display().to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let env = cli::Env {
            cwd: root.join("work"),
            home: root.join("home"),
            var: Arc::new(move |k| vars.get(k).cloned()),
            package: root.to_path_buf(),
        };
        let mut settings = config::settings::SettingsManager::create(&root.join("work"), &root.join("agent"), false);
        settings.set_project_trusted(case.at("trust") == true);
        let resolved = LocalResources::new(&env, settings).resolve();
        let sub = |s: &str| s.replace(&tmp_text, "<TMP>");
        for kind in RESOURCE_TYPES {
            let got: Vec<Value> = resolved
                .of(kind)
                .iter()
                .map(|r| {
                    json!({
                        "path": sub(&r.path),
                        "enabled": r.enabled,
                        "source": r.metadata.source,
                        "scope": r.metadata.scope.name(),
                        "origin": "top-level",
                        "baseDir": r.metadata.base_dir.as_deref().map(sub),
                    })
                })
                .collect();
            let want: Vec<Value> = case.at("resolved").at(kind.key())
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r.at("origin") == "top-level")
                .cloned()
                .collect();
            compared += want.len();
            if got != want {
                diffs.push(format!(
                    "{} {}:\nrust {}\nts   {}",
                    case.at("name"),
                    kind.key(),
                    ultron_json::to_json_string_pretty(&got),
                    ultron_json::to_json_string_pretty(&want)
                ));
            }
        }
    }
    assert!(compared > 0, "the recorded trees have top-level resources");
    assert!(diffs.is_empty(), "{}", diffs.join("\n"));
}
