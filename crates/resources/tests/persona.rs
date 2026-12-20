//! Persona tests: auto-nudge rule replayed against `fixtures/persona-nudge.json`,
//! decision conditions, chain count, persona prompt section, and proactive skills note.

use crate::common::{TempDir, obj};
use resources::persona::{
    Chain, MAX_NUDGES, NUDGE_TEXT, TurnEnd, decide, nudge_message, read_personality, should_nudge,
};
use resources::skills::{Skill, bundled_skills_note};
use resources::system_prompt::{BuildOptions, build_system_prompt};
use ultron_json::JsonValue;

fn fixture() -> JsonValue {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/persona-nudge.json"
    ))
    .unwrap();
    ultron_json::parse(&text).unwrap()
}

#[test]
fn persona_nudge_matches_hook_fixture() {
    let fixture = fixture();
    assert_eq!(fixture.get("nudge").and_then(JsonValue::as_str), Some(NUDGE_TEXT));
    assert_eq!(
        fixture.get("maxNudges").and_then(JsonValue::as_u64),
        Some(u64::from(MAX_NUDGES))
    );
    let cases = fixture.get("cases").and_then(JsonValue::as_array).unwrap();
    assert!(cases.len() > 100);
    for case in cases {
        let text = case.get("text").and_then(JsonValue::as_str).unwrap();
        let tools = case.get("tools").and_then(JsonValue::as_u64).unwrap() as usize;
        let expected = case.get("nudge") == Some(&JsonValue::Bool(true));
        assert_eq!(should_nudge(text, tools), expected, "{case}");
    }
}

fn due() -> TurnEnd<'static> {
    TurnEnd {
        persona: true,
        aborted: false,
        failed: false,
        pending_input: false,
        tool_calls: 1,
        text: "Patched it.\n\nNext I'll run the tests.",
        nudges: 0,
    }
}

#[test]
fn persona_decide_checks_all_fields() {
    assert!(decide(&due()));
    let off = [
        TurnEnd {
            persona: false,
            ..due()
        },
        TurnEnd {
            aborted: true,
            ..due()
        },
        TurnEnd {
            failed: true,
            ..due()
        },
        TurnEnd {
            pending_input: true,
            ..due()
        },
        TurnEnd {
            tool_calls: 0,
            ..due()
        },
        TurnEnd {
            text: "Next I'll run the tests. Shall I?",
            ..due()
        },
        TurnEnd {
            text: "Next I'll run the tests.\n\nAll 14 pass.",
            ..due()
        },
        TurnEnd {
            nudges: MAX_NUDGES,
            ..due()
        },
    ];
    for (index, end) in off.iter().enumerate() {
        assert!(!decide(end), "case {index}: {end:?}");
    }
    assert!(decide(&TurnEnd { nudges: 4, ..due() }));
    assert!(decide(&TurnEnd {
        text: "LET ME check that.",
        ..due()
    }));
}

fn assistant(text: &str, calls: usize) -> JsonValue {
    let mut content = vec![obj([
        ("type", JsonValue::from("text")),
        ("text", JsonValue::from(text)),
    ])];
    content.extend((0..calls).map(|idx| {
        obj([
            ("type", JsonValue::from("toolCall")),
            ("id", JsonValue::from(format!("t{idx}"))),
            ("name", JsonValue::from("rlm")),
        ])
    }));
    obj([
        ("role", JsonValue::from("assistant")),
        ("content", JsonValue::Array(content)),
    ])
}

#[test]
fn persona_chain_counts_and_resets() {
    let mut chain = Chain::default();
    let turn = |chain: &mut Chain| {
        chain.run_started();
        chain.assistant_message(&assistant("Looking.", 1));
        chain.assistant_message(&assistant("Next I'll run the tests.", 0));
    };
    let mut sent = Vec::new();
    for _ in 0..7 {
        turn(&mut chain);
        sent.extend(chain.run_ended(true, false, false, false));
    }
    assert_eq!(sent, [1, 2, 3, 4, 5]);
    chain.user_input();
    turn(&mut chain);
    assert_eq!(chain.run_ended(true, false, false, false), Some(1));

    turn(&mut chain);
    assert_eq!(chain.run_ended(true, true, false, false), None);
    turn(&mut chain);
    assert_eq!(chain.run_ended(true, false, false, false), None);
    chain.user_input();
    turn(&mut chain);
    assert_eq!(chain.run_ended(true, false, false, false), Some(1));

    turn(&mut chain);
    assert_eq!(chain.run_ended(true, false, false, true), None);
    assert_eq!(chain.nudges, 1);

    chain.run_started();
    chain.assistant_message(&assistant("I'll fix it.", 2));
    chain.assistant_message(&obj([
        ("role", JsonValue::from("assistant")),
        (
            "content",
            JsonValue::Array(vec![obj([
                ("type", JsonValue::from("toolCall")),
                ("id", JsonValue::from("x")),
            ])]),
        ),
    ]));
    assert_eq!((chain.tool_calls, chain.text.as_str()), (3, "I'll fix it."));
    chain.run_started();
    chain.assistant_message(&assistant("Let me look.", 0));
    assert_eq!(chain.run_ended(true, false, false, false), None);
}

#[test]
fn persona_nudge_message_shape() {
    let expected = obj([
        ("role", JsonValue::from("custom")),
        ("customType", JsonValue::from("ultron.nudge")),
        ("content", JsonValue::from(NUDGE_TEXT)),
        ("display", JsonValue::from(true)),
        (
            "details",
            obj([("nudge", JsonValue::from(2)), ("max", JsonValue::from(5))]),
        ),
        ("timestamp", JsonValue::from(7)),
    ]);
    assert_eq!(nudge_message(2, 7), expected);
}

#[test]
fn persona_reads_personality_file() {
    let dir = TempDir::new("persona");
    let warning = read_personality(dir.path()).unwrap_err();
    assert!(
        warning.starts_with(&format!(
            "persona: cannot read {}",
            dir.path().join("personality.md").display()
        )),
        "{warning}"
    );
    std::fs::write(dir.path().join("personality.md"), "\n# Ultron\n\nCold.\n\n").unwrap();
    assert_eq!(
        read_personality(dir.path()).unwrap().as_deref(),
        Some("# Ultron\n\nCold.")
    );
    std::fs::write(dir.path().join("personality.md"), " \n").unwrap();
    assert_eq!(read_personality(dir.path()).unwrap(), None);
}

#[test]
fn persona_section_order_in_prompt() {
    let options = BuildOptions {
        selected_tools: vec!["rlm".into()],
        context_files: vec![resources::context_files::ContextFile {
            path: "/p/AGENTS.md".into(),
            content: "Project rules.".into(),
        }],
        skills: vec![skill("/s/tidy/SKILL.md", false)],
        persona: Some("You are Ultron.".into()),
        ..BuildOptions::new("/p")
    };
    let prompt = build_system_prompt(&options, None).unwrap();
    let context = prompt.find("<project_context>").unwrap();
    let persona = prompt
        .find(&format!(
            "<persona>\nYou are Ultron.\n\n{}\n</persona>",
            resources::persona::GUARDRAILS
        ))
        .unwrap();
    let skills = prompt.find("<skills>").unwrap();
    assert!(context < persona && persona < skills, "{prompt}");
    let without = build_system_prompt(
        &BuildOptions {
            persona: None,
            ..options
        },
        None,
    )
    .unwrap();
    assert!(!without.contains("persona"), "{without}");
}

fn skill(path: &str, hidden: bool) -> Skill {
    Skill {
        name: path.split('/').nth_back(1).unwrap().into(),
        description: "Plan the work. Then do it.".into(),
        file_path: path.into(),
        base_dir: path.trim_end_matches("/SKILL.md").into(),
        source: "path".into(),
        disable_model_invocation: hidden,
        always_on_content: None,
    }
}

#[test]
fn bundled_skills_note_proactive_mode() {
    let skills = [skill("/b/pstack/plan/SKILL.md", true)];
    let reactive = bundled_skills_note(&skills, Some("/b"), false);
    assert_eq!(
        reactive,
        concat!(
            "Bundled skills in /b (<source>/<name>/SKILL.md). Read one only when the user ",
            "asks for it or the task plainly calls for that workflow; ordinary coding needs ",
            "none. The principles pstack's skills cite are ",
            "pstack/principle-<name>/SKILL.md.\n- pstack/plan: Plan the work."
        )
    );
    let proactive = bundled_skills_note(&skills, Some("/b"), true);
    assert_eq!(
        proactive,
        concat!(
            "Bundled skills in /b (<source>/<name>/SKILL.md). Use them on your own: when a ",
            "task fits one, read it and follow it without being asked, and say which in one ",
            "line. The principles pstack's skills cite are ",
            "pstack/principle-<name>/SKILL.md.\n- pstack/plan: Plan the work."
        )
    );
    let options = |proactive_skills| BuildOptions {
        selected_tools: vec!["rlm".into()],
        skills: skills.to_vec(),
        bundled_skills_dir: Some("/b".into()),
        proactive_skills,
        ..BuildOptions::new("/p")
    };
    assert!(
        build_system_prompt(&options(true), None)
            .unwrap()
            .contains("Use them on your own")
    );
    assert!(
        build_system_prompt(&options(false), None)
            .unwrap()
            .contains("Read one only when")
    );
    let mut with_principle = vec![
        skill("/b/pstack/plan/SKILL.md", true),
        skill("/b/pstack/principle-subtract-before-you-add/SKILL.md", true),
    ];
    let note = bundled_skills_note(&with_principle, Some("/b"), true);
    assert!(
        note.contains("pstack principles: subtract-before-you-add"),
        "expected principle index: {note}"
    );
    let mut sp = skill("/u/situational-principles/SKILL.md", true);
    sp.always_on_content = Some("already in prompt".into());
    with_principle.push(sp);
    assert!(
        !bundled_skills_note(&with_principle, Some("/b"), true).contains("pstack principles:"),
        "omitted when situational-principles is already always-on"
    );
}
