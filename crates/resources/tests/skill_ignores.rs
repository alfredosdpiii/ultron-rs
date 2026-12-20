//! `.gitignore`, `.ignore` and `.fdignore` inside skill directories, replayed from
//! `fixtures/skill-ignores.json`.

use crate::common::{TempDir, obj, opt_str};
use resources::skills::{LoadSkillsOptions, load_skills};
use std::path::Path;
use ultron_json::JsonValue;

#[test]
fn skill_dirs_honour_ignore_files() {
    let fixture = ultron_json::parse(include_str!("../fixtures/skill-ignores.json"))
        .expect("skill-ignores.json parses");
    let tree = fixture.get("tree").and_then(JsonValue::as_array).unwrap();
    let cases = fixture.get("cases").and_then(JsonValue::as_array).unwrap();

    for case in cases {
        let dir = TempDir::new("skill-ignores");
        let root = std::fs::canonicalize(dir.path()).unwrap().display().to_string();
        for entry in tree {
            let rel = entry.get_index(0).and_then(JsonValue::as_str).unwrap();
            let content = entry.get_index(1).and_then(JsonValue::as_str).unwrap();
            let full = Path::new(&root).join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, content).unwrap();
        }
        let paths: Vec<String> = case
            .get("skillPaths")
            .and_then(JsonValue::as_array)
            .unwrap()
            .iter()
            .map(|item| item.as_str().unwrap().replace("$ROOT", &root))
            .collect();
        let result = load_skills(&LoadSkillsOptions {
            cwd: &format!("{root}/proj"),
            agent_dir: &format!("{root}/agent"),
            home: "/nonexistent-home",
            skill_paths: &paths,
            include_defaults: case.get("includeDefaults").and_then(JsonValue::as_bool).unwrap(),
        });
        let scrub = |text: &str| text.replace(&root, "$ROOT");
        let skills: Vec<JsonValue> = result
            .skills
            .iter()
            .map(|skill| {
                obj([
                    ("name", JsonValue::from(skill.name.clone())),
                    ("filePath", JsonValue::from(scrub(&skill.file_path))),
                    ("baseDir", JsonValue::from(scrub(&skill.base_dir))),
                ])
            })
            .collect();
        assert_eq!(
            &JsonValue::Array(skills),
            case.get("skills").unwrap(),
            "{:?}",
            case.get("skillPaths")
        );
        let diagnostics: Vec<JsonValue> = result
            .diagnostics
            .iter()
            .map(|diag| {
                obj([
                    ("type", JsonValue::from(diag.kind)),
                    ("message", JsonValue::from(scrub(&diag.message))),
                    ("path", opt_str(diag.path.as_deref().map(scrub))),
                ])
            })
            .collect();
        assert_eq!(
            &JsonValue::Array(diagnostics),
            case.get("diagnostics").unwrap(),
            "{:?}",
            case.get("skillPaths")
        );
    }
}
