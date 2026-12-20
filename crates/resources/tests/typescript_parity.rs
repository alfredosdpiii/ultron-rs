//! Replays `fixtures/prompts.json` (recorded from the TypeScript sources):
//! the Rust loaders and prompt builders must produce identical text on the same temp trees.

use crate::common::{TempDir, obj, opt_str};
use resources::Diagnostic;
use resources::context_files::{ContextFile, load_project_context_files};
use resources::prompt_files::load_prompt_files;
use resources::prompt_templates::PromptTemplate;
use resources::prompt_templates::expand_prompt_template;
use resources::prompt_templates::load_prompt_templates;
use resources::prompt_templates::parse_command_args;
use resources::prompt_templates::substitute_args;
use resources::runtime_guide::{
    EventDelivery, ExtensionToolSummary, GuideReader, RuntimeGuideOptions, rlm_runtime_prompt,
    rlm_tool_guidelines,
};
use resources::skills::{
    LoadSkillsOptions, Skill, apply_always_skills, load_skills, load_skills_from_dir,
};
use resources::system_prompt::{
    BuildOptions, DocPaths, build_system_prompt, build_system_prompt_sections,
};
use std::fs;
use std::path::Path;
use std::process::Command;
use ultron_json::JsonValue;

fn fixture() -> JsonValue {
    let text =
        fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/prompts.json"))
            .unwrap();
    ultron_json::parse(&text).unwrap()
}

fn make_bundled_tree(fx: &JsonValue) -> (TempDir, String) {
    let dir = TempDir::new("bundled");
    let root = fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let defaults = fx
        .get("prompts")
        .and_then(JsonValue::as_array)
        .unwrap()
        .iter()
        .find(|case| case.get("name").and_then(JsonValue::as_str) == Some("defaults"))
        .unwrap();
    let text = defaults.get("text").and_then(JsonValue::as_str).unwrap();
    let start = text.find("Bundled skills in $BUNDLED").unwrap();
    let end = text[start..].find("\n</skills>").unwrap() + start;

    let mut count = 0usize;
    for line in text[start..end].lines().skip(1) {
        let Some((rel, desc)) = line.strip_prefix("- ").and_then(|row| row.split_once(": ")) else {
            continue;
        };
        write_bundled_skill(&root, rel, desc);
        count += 1;
    }

    let total = fx.get("bundledCount").and_then(JsonValue::as_u64).unwrap() as usize;
    for idx in count..total {
        let rel = format!("pstack/principle-p{idx}");
        write_bundled_skill(&root, &rel, &format!("Principle {idx}."));
    }
    (dir, root)
}

fn write_bundled_skill(root: &str, rel: &str, desc: &str) {
    let name = rel.rsplit('/').next().unwrap();
    let full = Path::new(root).join(rel).join("SKILL.md");
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    let escaped = desc.replace('\\', "\\\\").replace('"', "\\\"");
    let content = format!(
        "---\nname: {name}\ndescription: \"{escaped}\"\ndisable-model-invocation: true\n---\n"
    );
    fs::write(&full, content).unwrap();
}

fn make_tree(spec: &JsonValue) -> (TempDir, String) {
    let dir = TempDir::new("parity");
    let root = fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    for entry in spec.as_array().unwrap() {
        let path = entry.get_index(0).and_then(JsonValue::as_str).unwrap();
        let full = Path::new(&root).join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        let content = entry.get_index(1).unwrap();
        if content.is_null() {
            let target = entry.get_index(2).and_then(JsonValue::as_str).unwrap();
            std::os::unix::fs::symlink(target, &full).unwrap();
        } else if !path.ends_with("/.dir") {
            fs::write(&full, content.as_str().unwrap()).unwrap();
        }
    }
    (dir, root)
}

fn scrub(text: &str, root: &str, bundled: Option<&str>) -> String {
    let out = text.replace(root, "$ROOT");
    match bundled {
        Some(dir) => out.replace(dir, "$BUNDLED"),
        None => out,
    }
}

fn diag_json(diag: &Diagnostic, root: &str) -> JsonValue {
    let collision = match &diag.collision {
        Some((winner, loser)) => JsonValue::Array(vec![
            JsonValue::from(scrub(winner, root, None)),
            JsonValue::from(scrub(loser, root, None)),
        ]),
        None => JsonValue::Null,
    };
    obj([
        ("type", JsonValue::from(diag.kind)),
        ("message", JsonValue::from(scrub(&diag.message, root, None))),
        (
            "path",
            opt_str(diag.path.as_ref().map(|path| scrub(path, root, None))),
        ),
        ("collision", collision),
    ])
}

fn skill_json(skill: &Skill, root: &str) -> JsonValue {
    let source = if skill.source == "path" {
        "temporary"
    } else {
        skill.source.as_str()
    };
    obj([
        ("name", JsonValue::from(skill.name.clone())),
        ("description", JsonValue::from(skill.description.clone())),
        ("filePath", JsonValue::from(scrub(&skill.file_path, root, None))),
        ("baseDir", JsonValue::from(scrub(&skill.base_dir, root, None))),
        ("source", JsonValue::from(source)),
        (
            "disableModelInvocation",
            JsonValue::from(skill.disable_model_invocation),
        ),
        ("alwaysOnContent", opt_str(skill.always_on_content.clone())),
    ])
}

fn without_yaml_messages(mut diagnostics: JsonValue) -> JsonValue {
    for diag in diagnostics.as_array_mut().unwrap() {
        let is_yaml = diag
            .get("path")
            .and_then(JsonValue::as_str)
            .is_some_and(|path| path.contains("badyaml") || path.ends_with("bad.md"));
        if is_yaml && let Some(map) = diag.as_object_mut() {
            map.insert("message".into(), JsonValue::from("<yaml error>"));
        }
    }
    diagnostics
}

fn assert_text(actual: &str, expected: &str, what: &str) {
    if actual != expected {
        let at = actual
            .bytes()
            .zip(expected.bytes())
            .take_while(|(lhs, rhs)| lhs == rhs)
            .count();
        let from = at.saturating_sub(80);
        panic!(
            "{what}: differs at byte {at}\n  rust: {:?}\n  ts:   {:?}",
            actual.get(from..(at + 80).min(actual.len())),
            expected.get(from..(at + 80).min(expected.len()))
        );
    }
}

fn strings(value: Option<&JsonValue>) -> Vec<String> {
    value
        .and_then(JsonValue::as_array)
        .map_or_default(|arr| {
            arr.iter()
                .map(|item| item.as_str().unwrap().to_string())
                .collect()
        })
}

fn pairs(value: Option<&JsonValue>) -> Vec<(String, String)> {
    value
        .and_then(JsonValue::as_object)
        .map_or_default(|map| {
            map.iter()
                .map(|(key, val)| (key.clone(), val.as_str().unwrap().to_string()))
                .collect()
        })
}

fn init_git_worktree(root: &str) {
    let repo = format!("{root}/repo");
    for args in [
        vec!["init", "-q"],
        vec!["add", "."],
        vec![
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "init",
        ],
        vec!["worktree", "add", "-q", "--detach", "wt/one"],
    ] {
        let status = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap();
        assert!(status.success());
    }
}

#[test]
fn context_files_match_typescript() {
    let fx = fixture();
    let trees = fx.get("trees").unwrap();
    for case in fx.get("context").and_then(JsonValue::as_array).unwrap() {
        let tree_name = case.get("tree").and_then(JsonValue::as_str).unwrap();
        let (_guard, root) = make_tree(trees.get(tree_name).unwrap());
        if case.get("git") == Some(&JsonValue::Bool(true)) {
            init_git_worktree(&root);
        }
        let cwd = format!("{root}/{}", case.get("cwd").and_then(JsonValue::as_str).unwrap());
        let agent = format!(
            "{root}/{}",
            case.get("agentDir").and_then(JsonValue::as_str).unwrap()
        );
        let files: Vec<JsonValue> = load_project_context_files(&cwd, &agent, "/nonexistent-home")
            .iter()
            .map(|file| {
                obj([
                    ("path", JsonValue::from(scrub(&file.path, &root, None))),
                    ("content", JsonValue::from(file.content.clone())),
                ])
            })
            .collect();
        assert_eq!(
            &JsonValue::Array(files),
            case.get("files").unwrap(),
            "cwd {:?}",
            case.get("cwd")
        );
    }
}

#[test]
fn skill_loading_matches_typescript() {
    let fx = fixture();
    let skills_tree = fx.get("trees").unwrap().get("skills").unwrap();
    for case in fx.get("skills").and_then(JsonValue::as_array).unwrap() {
        let (_guard, root) = make_tree(skills_tree);
        let paths: Vec<String> = strings(case.get("skillPaths"))
            .iter()
            .map(|path| path.replace("$ROOT", &root))
            .collect();
        let result = load_skills(&LoadSkillsOptions {
            cwd: &format!("{root}/proj"),
            agent_dir: &format!("{root}/agent"),
            home: "/nonexistent-home",
            skill_paths: &paths,
            include_defaults: case
                .get("includeDefaults")
                .and_then(JsonValue::as_bool)
                .unwrap(),
        });
        let skills: Vec<JsonValue> = result
            .skills
            .iter()
            .map(|skill| skill_json(skill, &root))
            .collect();
        assert_eq!(
            &JsonValue::Array(skills),
            case.get("skills").unwrap(),
            "case {:?}",
            case.get("skillPaths")
        );
        let diagnostics: Vec<JsonValue> = result
            .diagnostics
            .iter()
            .map(|diag| diag_json(diag, &root))
            .collect();
        assert_eq!(
            without_yaml_messages(JsonValue::Array(diagnostics)),
            without_yaml_messages(case.get("diagnostics").unwrap().clone())
        );
    }
}

fn prompt_base(
    fx: &JsonValue,
    root: &str,
    bundled_root: &str,
) -> (Vec<Skill>, Vec<Skill>, Vec<ContextFile>) {
    let mut loaded = load_skills(&LoadSkillsOptions {
        cwd: &format!("{root}/proj"),
        agent_dir: &format!("{root}/agent"),
        home: "/nonexistent-home",
        skill_paths: &[],
        include_defaults: true,
    })
    .skills;
    let always_fx = fx.get("always").unwrap();
    let diagnostics = apply_always_skills(&mut loaded, &strings(always_fx.get("names")));
    let diag_vals: Vec<JsonValue> = diagnostics
        .iter()
        .map(|diag| diag_json(diag, root))
        .collect();
    assert_eq!(
        &JsonValue::Array(diag_vals),
        always_fx.get("diagnostics").unwrap()
    );
    let always: Vec<JsonValue> = loaded.iter().map(|skill| skill_json(skill, root)).collect();
    assert_eq!(&JsonValue::Array(always), always_fx.get("skills").unwrap());
    let bundled: Vec<Skill> = load_skills_from_dir(bundled_root, "bundled")
        .skills
        .into_iter()
        .map(|skill| Skill {
            disable_model_invocation: true,
            ..skill
        })
        .collect();
    assert_eq!(
        bundled.len() as u64,
        fx.get("bundledCount").and_then(JsonValue::as_u64).unwrap()
    );
    let context = load_project_context_files(
        &format!("{root}/proj"),
        &format!("{root}/agent"),
        "/nonexistent-home",
    );
    (loaded, bundled, context)
}

fn tool_guidelines_from(input: &JsonValue) -> Vec<(String, Vec<String>)> {
    let Some(map) = input.get("toolGuidelines").and_then(JsonValue::as_object) else {
        return Vec::new();
    };
    map.iter()
        .map(|(key, val)| (key.clone(), strings(Some(val))))
        .collect()
}

fn build_prompt_case_options(
    case: &JsonValue,
    root: &str,
    bundled_root: &str,
    doc_paths: &DocPaths,
    loaded: &[Skill],
    bundled: &[Skill],
    context: &[ContextFile],
) -> BuildOptions {
    let input = case.get("input").unwrap();
    let mut options = BuildOptions::new(&format!("{root}/proj"));

    if let Some(cwd) = input.get("cwd").and_then(JsonValue::as_str) {
        options.cwd = cwd.to_string();
    }
    if input.get("selectedTools").is_some_and(JsonValue::is_array) {
        options.selected_tools = strings(input.get("selectedTools"));
    }

    options.tool_snippets = pairs(input.get("toolSnippets"));
    options.tool_guidelines = tool_guidelines_from(input);
    options.prompt_guidelines = strings(input.get("promptGuidelines"));
    options.custom_prompt = input.get("customPrompt").and_then(JsonValue::as_str).map(String::from);
    options.append_system_prompt = input
        .get("appendSystemPrompt")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string();
    options.sections = pairs(input.get("sections"));

    options.engineering = input.get("engineering") == Some(&JsonValue::Bool(true));
    options.include_harness_docs = input.get("includeHarnessDocs") != Some(&JsonValue::Bool(false));
    options.doc_paths = doc_paths.clone();
    options.bundled_skills_dir = Some(bundled_root.to_string());

    options.skills = match case.get("skillsFrom").and_then(JsonValue::as_str) {
        Some("all") => loaded.iter().chain(bundled).cloned().collect(),
        Some("hidden") => loaded
            .iter()
            .filter(|skill| skill.disable_model_invocation)
            .cloned()
            .collect(),
        _ => vec![],
    };
    options.context_files =
        if case.get("contextFrom").and_then(JsonValue::as_str) == Some("loaded") {
            context.to_vec()
        } else {
            vec![]
        };
    options
}

#[test]
fn system_prompts_match_typescript() {
    let fx = fixture();
    let (_guard, root) = make_tree(fx.get("trees").unwrap().get("skills").unwrap());
    let (_bundled_guard, bundled_root) = make_bundled_tree(&fx);
    let (loaded, bundled, context) = prompt_base(&fx, &root, &bundled_root);

    let docs = fx.get("docPaths").unwrap();
    let doc_paths = DocPaths {
        readme: docs.get("readme").and_then(JsonValue::as_str).unwrap().to_string(),
        docs: docs.get("docs").and_then(JsonValue::as_str).unwrap().to_string(),
        examples: docs.get("examples").and_then(JsonValue::as_str).unwrap().to_string(),
    };

    let mut checked = 0;
    for case in fx.get("prompts").and_then(JsonValue::as_array).unwrap() {
        let name = case.get("name").and_then(JsonValue::as_str).unwrap();

        if let Some(error) = case.get("error").and_then(JsonValue::as_str) {
            let bad = name.strip_prefix("invalid:").unwrap();
            let options = BuildOptions {
                sections: vec![(bad.to_string(), "x".to_string())],
                ..BuildOptions::new("/")
            };
            assert_eq!(build_system_prompt_sections(&options).unwrap_err(), error);
            checked += 1;
            continue;
        }

        let options = build_prompt_case_options(
            case,
            &root,
            &bundled_root,
            &doc_paths,
            &loaded,
            &bundled,
            &context,
        );
        let text = build_system_prompt(&options, None).unwrap();
        assert_text(
            &scrub(&text, &root, Some(&bundled_root)),
            case.get("text").and_then(JsonValue::as_str).unwrap(),
            name,
        );

        let sections: Vec<JsonValue> = build_system_prompt_sections(&options)
            .unwrap()
            .iter()
            .map(|(key, val)| {
                JsonValue::Array(vec![
                    JsonValue::from(key.clone()),
                    JsonValue::from(scrub(val, &root, Some(&bundled_root))),
                ])
            })
            .collect();
        assert_eq!(
            &JsonValue::Array(sections),
            case.get("sections").unwrap(),
            "prompt case {name}"
        );
        checked += 1;
    }
    assert_eq!(checked, 15);
}

fn parse_ext_tools(opts: &JsonValue) -> Vec<ExtensionToolSummary> {
    let Some(arr) = opts.get("extensionTools").and_then(JsonValue::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .map(|tool| ExtensionToolSummary {
            name: tool.get("name").and_then(JsonValue::as_str).unwrap().to_string(),
            description: tool
                .get("description")
                .and_then(JsonValue::as_str)
                .unwrap()
                .to_string(),
        })
        .collect()
}

fn parse_delivery(opts: &JsonValue) -> EventDelivery {
    match opts.get("delivery").and_then(JsonValue::as_str) {
        Some("next-call") => EventDelivery::NextCall,
        Some("off") => EventDelivery::Off,
        Some(_) => EventDelivery::Wake,
        None if opts.get("asyncEvents") == Some(&JsonValue::Bool(false)) => EventDelivery::Off,
        None => EventDelivery::Wake,
    }
}

#[test]
fn runtime_guide_matches_typescript() {
    let fx = fixture();
    for case in fx.get("runtime").and_then(JsonValue::as_array).unwrap() {
        let tools_owned = strings(case.get("tools"));
        let tools: Vec<&str> = tools_owned.iter().map(String::as_str).collect();
        let opts = case.get("options").unwrap();

        let options = RuntimeGuideOptions {
            delivery: parse_delivery(opts),
            external_root: opts.get("externalRoot") == Some(&JsonValue::Bool(true)),
            hints: opts.get("hints") == Some(&JsonValue::Bool(true)),
            extension_tools: parse_ext_tools(opts),
            mcp_servers: strings(opts.get("mcpServers")),
            native_extension_tools: strings(opts.get("nativeExtensionTools")),
            durable_apis: false,
            reader: GuideReader::Root,
            host_waits: false,
            ..RuntimeGuideOptions::default()
        };

        match case.get("text").and_then(JsonValue::as_str) {
            Some(expected) => assert_text(
                &rlm_runtime_prompt(&tools, &options).unwrap(),
                expected,
                "runtime guide",
            ),
            None => assert_eq!(rlm_runtime_prompt(&tools, &options), None),
        }
    }

    for case in fx.get("guidelines").and_then(JsonValue::as_array).unwrap() {
        let tools_owned = strings(case.get("tools"));
        let tools: Vec<&str> = tools_owned.iter().map(String::as_str).collect();
        assert_eq!(rlm_tool_guidelines(&tools), strings(case.get("lines")));
    }
}

fn template_json(tpl: &PromptTemplate, root: &str) -> JsonValue {
    let scope = if tpl.scope == "path" {
        "temporary"
    } else {
        tpl.scope
    };
    obj([
        ("name", JsonValue::from(tpl.name.clone())),
        ("description", JsonValue::from(tpl.description.clone())),
        ("argumentHint", opt_str(tpl.argument_hint.clone())),
        ("content", JsonValue::from(tpl.content.clone())),
        ("scope", JsonValue::from(scope)),
        ("filePath", JsonValue::from(scrub(&tpl.file_path, root, None))),
    ])
}

#[test]
fn prompt_templates_match_typescript() {
    let fx = fixture();
    let (_guard, root) = make_tree(fx.get("trees").unwrap().get("prompts").unwrap());
    let (cwd, agent) = (format!("{root}/proj"), format!("{root}/agent"));

    for case in fx.get("templates").and_then(JsonValue::as_array).unwrap() {
        let paths: Vec<String> = strings(case.get("promptPaths"))
            .iter()
            .map(|path| path.replace("$ROOT", &root))
            .collect();
        let result = load_prompt_templates(
            &cwd,
            &agent,
            "/nonexistent-home",
            &paths,
            case.get("includeDefaults")
                .and_then(JsonValue::as_bool)
                .unwrap(),
        );

        let templates: Vec<JsonValue> = result
            .templates
            .iter()
            .map(|tpl| template_json(tpl, &root))
            .collect();
        assert_eq!(
            &JsonValue::Array(templates),
            case.get("templates").unwrap(),
            "paths {:?}",
            case.get("promptPaths")
        );

        let diagnostics: Vec<JsonValue> = result
            .diagnostics
            .iter()
            .map(|diag| diag_json(diag, &root))
            .collect();
        assert_eq!(
            without_yaml_messages(JsonValue::Array(diagnostics)),
            without_yaml_messages(case.get("diagnostics").unwrap().clone())
        );
    }

    let loaded = load_prompt_templates(&cwd, &agent, "/nonexistent-home", &[], true).templates;
    for case in fx.get("expand").and_then(JsonValue::as_array).unwrap() {
        let text = case.get("text").and_then(JsonValue::as_str).unwrap();
        assert_eq!(
            expand_prompt_template(text, &loaded),
            case.get("out").and_then(JsonValue::as_str).unwrap(),
            "expand {text:?}"
        );
    }
}

#[test]
fn template_arguments_match_typescript() {
    let fx = fixture();
    for case in fx.get("parseArgs").and_then(JsonValue::as_array).unwrap() {
        let input = case.get("input").and_then(JsonValue::as_str).unwrap();
        assert_eq!(parse_command_args(input), strings(case.get("args")), "{input}");
    }
    for case in fx.get("substitute").and_then(JsonValue::as_array).unwrap() {
        let content = case.get("content").and_then(JsonValue::as_str).unwrap();
        let args = strings(case.get("args"));
        assert_eq!(
            substitute_args(content, &args),
            case.get("out").and_then(JsonValue::as_str).unwrap(),
            "{content:?} {args:?}"
        );
    }
}

#[test]
fn prompt_files_match_typescript() {
    let fx = fixture();
    let (_guard, root) = make_tree(fx.get("trees").unwrap().get("systemFiles").unwrap());
    for case in fx.get("promptFiles").and_then(JsonValue::as_array).unwrap() {
        let fix = |val: Option<&JsonValue>| {
            val.and_then(JsonValue::as_str)
                .map(|text| text.replace("$ROOT", &root))
        };
        let system = fix(case.get("systemPrompt"));
        let appends: Option<Vec<String>> = case
            .get("appendSystemPrompt")
            .and_then(JsonValue::as_array)
            .map(|arr| arr.iter().filter_map(|item| fix(Some(item))).collect());
        let files = load_prompt_files(
            &format!("{root}/{}", case.get("cwd").and_then(JsonValue::as_str).unwrap()),
            &format!(
                "{root}/{}",
                case.get("agentDir").and_then(JsonValue::as_str).unwrap()
            ),
            "/nonexistent-home",
            case.get("trusted").and_then(JsonValue::as_bool).unwrap(),
            system.as_deref(),
            appends.as_deref(),
        );
        let actual = obj([
            ("systemPrompt", opt_str(files.system_prompt.map(|val| scrub(&val, &root, None)))),
            (
                "systemPromptSource",
                opt_str(files.system_prompt_source.map(|val| scrub(&val, &root, None))),
            ),
            (
                "appendSystemPrompt",
                JsonValue::Array(
                    files
                        .append_system_prompt
                        .iter()
                        .map(|val| JsonValue::from(scrub(val, &root, None)))
                        .collect(),
                ),
            ),
            (
                "appendSources",
                JsonValue::Array(
                    files
                        .append_sources
                        .iter()
                        .map(|val| JsonValue::from(scrub(val, &root, None)))
                        .collect(),
                ),
            ),
        ]);
        assert_eq!(&actual, case.get("out").unwrap(), "case {case}");
    }
}

#[test]
fn runtime_guide_swarm_apis_durable() {
    let tools = ["rlm"];
    let plain = rlm_runtime_prompt(&tools, &RuntimeGuideOptions::default()).unwrap();
    let swarm = rlm_runtime_prompt(
        &tools,
        &RuntimeGuideOptions {
            durable_apis: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!plain.contains("rlm.ask"));
    for needle in [
        "keep=True",
        "await rlm.ask(h, question)",
        "swarm.route",
        "board",
        "notes",
        "help(swarm)",
        "rlm.images.generate",
        "schedule.every",
        "diagram.mermaid",
    ] {
        assert!(swarm.contains(needle), "{needle}");
    }
    let at = swarm.find("Persistent agents:").unwrap();
    assert!(swarm[..at].contains("## Delegation"));
    let close = "(`help(budget.estimate)`).";
    let end = at + swarm[at..].find(close).unwrap() + close.len();
    assert!(swarm[at..end].contains("`help(swarm)`.\n`context=\"retrieve\"`"));
    let ergonomics = swarm.find("\n- Batch concurrent awaits with").unwrap();
    let procedure = swarm.find("\n- Procedure skills (`procedure:`):").unwrap();
    assert!(ergonomics < procedure);
    let close = "(`help(skills.run)`).";
    let memory = procedure + swarm[procedure..].find(close).unwrap() + close.len();
    assert!(swarm[memory..].starts_with("\n- Long-term memory is for"));
    let typed = swarm.find(" A fact tied to files can be typed:").unwrap();
    let stale_end = "once that text is gone.";
    let typed_end = typed + swarm[typed..].find(stale_end).unwrap() + stale_end.len();
    assert!(swarm[typed..typed_end].contains("path_globs"));
    assert!(swarm[typed..typed_end].contains("\"quote\""));

    let mut cursor = typed_end;
    for (line, end_marker) in [
        ("\n- `await sessions.search(", "(`help(sessions)`)."),
        ("\n- `await judge.decide(", "(`help(judge)`)."),
        ("\n- Before changing a config key", "(`help(knowledge)`)."),
        ("\n- `await rlm.images.generate(", "(`help(rlm.images)`)."),
        (
            "\n- Interpret explicit requests like",
            "permission to monitor never grants permission for unrelated outward actions.",
        ),
        ("\n- `await diagram.mermaid(", "(`help(diagram)`)."),
    ] {
        assert!(swarm[cursor..].starts_with(line), "{line} at {}", &swarm[cursor..]);
        cursor += swarm[cursor..].find(end_marker).unwrap() + end_marker.len();
    }
    assert_eq!(cursor, swarm.len());

    let without = format!(
        "{}{}{}{}",
        &swarm[..at - 1],
        &swarm[end..ergonomics],
        &swarm[memory..typed],
        &swarm[cursor..]
    )
    .replacen(
        concat!(
            "- Long-term memory is for what you cannot see next time: unwritten conventions, ",
            "gotchas and their fixes, the user's preferences and decisions, theories you ",
            "tested; not what the repo, git or a command already shows. Keep something when ",
            "the user asks or it is clearly worth it. `memory.prepare(query)` recalls it, "
        ),
        "- `memory.prepare(query)` recalls long-term memory, ",
        1,
    )
    .replacen(
        concat!(
            ". When automatic memory is on, a `[memory]` message before a user message is ",
            "what was recalled for it, and summaries are kept for you; call these for ",
            "anything else."
        ),
        "; neither runs on its own.",
        1,
    );
    assert_eq!(without, plain);
}
