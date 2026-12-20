//! Paths no cell may write (`FileHooks::protect`): the profile's settings, keys and skills.

use crate::common::{field, tempdir};
use host::Guard;
use host::file_hooks::{FileHooks, GuardRecord};
use std::sync::{Arc, Mutex};
use ultron_json::JsonValue;

#[test]
fn cell_cannot_write_protected_paths() {
    let dir = tempdir();
    let root = dir.path().canonicalize().unwrap();
    let (home, cwd) = (root.join("home"), root.join("work"));
    let agent = home.join(".ultron/agent");
    std::fs::create_dir_all(agent.join("skills")).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    std::os::unix::fs::symlink(&agent, cwd.join("profile")).unwrap();

    let hooks = FileHooks::new(&cwd);
    let records: Arc<Mutex<Vec<JsonValue>>> = Arc::default();
    let sink = records.clone();
    hooks.on_record(Arc::new(move |record: &GuardRecord| {
        sink.lock().unwrap().push(record.to_json());
    }));
    let protected =
        ["settings.json", "auth.json", "skills", "skill-proposals"].map(|name| agent.join(name));
    hooks.protect(protected.to_vec(), &home);

    let settings = agent.join("settings.json").display().to_string();
    let refusal = |path: &std::path::Path| {
        format!(
            concat!(
                "[Ultron] {target} is the user's to change ",
                "(the profile's settings, keys and skills): a cell may not write it. ",
                "Ask the user to make the change."
            ),
            target = path.display()
        )
    };

    for target in [
        settings.clone(),
        agent.join("auth.json").display().to_string(),
        agent.join("skills/flaky/SKILL.md").display().to_string(),
        "profile/skill-proposals/x/SKILL.md".to_string(),
    ] {
        let answer = hooks.before_write("root", &target, "x");
        assert_eq!(field(&answer, "blocked").as_bool(), Some(true), "{target}: {answer}");
    }
    assert_eq!(
        field(&hooks.before_write("root", &settings, "{}"), "reason").as_str(),
        Some(refusal(&agent.join("settings.json")).as_str())
    );
    assert_eq!(
        field(&hooks.before_write("root", "src/app.py", "x = 1\n"), "blocked").as_bool(),
        Some(false)
    );
    assert_eq!(
        field(
            &hooks.before_write(
                "root",
                &agent.join("sessions/s.jsonl").display().to_string(),
                "{}"
            ),
            "blocked"
        )
        .as_bool(),
        Some(false)
    );

    for command in [
        "echo '{}' > ~/.ultron/agent/settings.json",
        "cp evil.md $HOME/.ultron/agent/skills/x/SKILL.md",
        &format!("tee {settings} < /dev/stdin"),
        "rm -f ~/.ultron/agent/settings.json",
        "truncate -s 0 ~/.ultron/agent/auth.json",
        "python3 -c \"open('/tmp/x', 'w')\" ~/.ultron/agent/settings.json",
        "bash -c 'echo x > ~/.ultron/agent/settings.json'",
    ] {
        let expected_path = if command.contains("skills") {
            agent.join("skills")
        } else if command.contains("auth.json") {
            agent.join("auth.json")
        } else {
            agent.join("settings.json")
        };
        assert_eq!(
            hooks.before_shell("root", command),
            Some(refusal(&expected_path)),
            "{command}"
        );
    }
    assert_eq!(
        hooks.before_shell("root", "cat ~/.ultron/agent/settings.json"),
        None
    );
    assert_eq!(hooks.before_shell("root", "echo hi > notes.txt"), None);

    let records = records.lock().unwrap();
    assert!(
        records.iter().all(|rec| {
            field(rec, "guard").as_str() == Some("Ultron")
                && field(rec, "outcome").as_str() == Some("blocked")
        }),
        "{records:?}"
    );
    assert_eq!(records.len(), 12);
}
