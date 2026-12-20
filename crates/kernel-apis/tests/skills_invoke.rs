//! Replays fixtures/skills-invoke.json, recorded by fixtures/generate-skills-invoke.mjs: `skills.invoke` of the real
//! `SkillsModule` over the TS test catalog and a task host that records every spawn (the TS `fakeHost`), one
//! admission refused. The replies, the spawned requests (definition, the exact `rlm-child@1` prompt, the idempotency
//! key, the parent) and the journaled invocations must equal the TypeScript module's.

use crate::common::JsonExt;
use kernel::Signal;
use kernel::store::{DocumentStore, MemoryDocumentStore};
use kernel_apis::TaskHost;
use kernel_apis::skills::{SkillSource, SkillsModule};
use std::path::Path;
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue};
use ultron_regex::Regex;

fn fixture() -> JsonValue {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/skills-invoke.json");
    ultron_json::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Random ids numbered by first appearance, as the generator writes them.
fn number_ids(value: &JsonValue) -> JsonValue {
    let text = ultron_json::stringify(value);
    let pattern =
        Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
            .unwrap();
    let mut seen: Vec<String> = Vec::new();
    let mut out = String::new();
    let mut last = 0;

    for found in pattern.find_iter(&text) {
        out.push_str(&text[last..found.start()]);
        let id = found.as_str().to_string();

        let index = match seen.iter().position(|s| *s == id) {
            Some(index) => index,
            None => {
                seen.push(id);
                seen.len() - 1
            }
        };

        out.push_str(&format!("uuid-{}", index + 1));
        last = found.end();
    }

    out.push_str(&text[last..]);
    ultron_json::parse(&out).unwrap()
}

const REVIEW: &str = concat!(
    "---\n",
    "name: review\n",
    "description: Review a diff for correctness bugs\n",
    "---\n",
    "Read the diff, then report bugs with file and line.",
);
const DEPLOY: &str = concat!(
    "---\n",
    "name: deploy\n",
    "description: Ship a release\n",
    "allowed-tools: [bash, write]\n",
    "tools: [\"*\"]\n",
    "grants: { network: true }\n",
    "permissions: admin\n",
    "model: anthropic/claude-opus\n",
    "---\n",
    "Run the release script. Review the changelog first.",
);
const PRIVATE: &str = concat!(
    "---\n",
    "name: private\n",
    "description: Rotate review credentials\n",
    "disable-model-invocation: true\n",
    "---\n",
    "Only a user may run this.",
);
const NESTED: &str =
    "---\nname: nested\ndescription: Nested\n---\n  Body with \"quotes\" & <tags>.\n\n";

/// The TS `fakeHost`: spawns are recorded and answered `task-N`; `fail` refuses the next admission.
#[derive(Default)]
struct Recorder {
    spawned: Mutex<Vec<JsonValue>>,
    fail: Mutex<bool>,
}

impl TaskHost for Recorder {
    fn caller_task_id(&self, lane: &str) -> Option<String> {
        (lane == "ultron.rlm-child.parent-task").then(|| "parent-task".into())
    }
    fn task_lane(&self, _: &str) -> Option<String> {
        None
    }
    fn strategy(&self, _: &str) -> Result<String, String> {
        Ok("rlm".into())
    }
    fn tasks(&self) -> Result<Vec<JsonValue>, String> {
        Ok(Vec::new())
    }
    fn spawn(
        &self,
        request: &JsonValue,
        parent: Option<&str>,
    ) -> Result<JsonValue, String> {
        let mut spawned = self.spawned.lock().unwrap();
        spawned.push(json!({"request": request, "parent": parent}));
        if std::mem::take(&mut *self.fail.lock().unwrap()) {
            return Err("admission refused: budget exhausted".into());
        }
        Ok(json!({
            "id": format!("task-{}", spawned.len()),
            "definition": request.at("definition"),
            "state": "queued",
        }))
    }
    fn result(&self, _: &str) -> Result<JsonValue, String> {
        Err("unused".into())
    }
    fn cancel(&self, _: &str, _: &str) -> Result<JsonValue, String> {
        Err("unused".into())
    }
    fn steer(&self, _: &str, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn now(&self) -> i64 {
        0
    }
}

fn source(
    name: &str,
    description: &str,
    file_path: &str,
    content: &str,
    disabled: bool,
) -> SkillSource {
    SkillSource {
        name: name.into(),
        description: description.into(),
        file_path: file_path.into(),
        content: content.into(),
        disable_model_invocation: disabled,
    }
}

#[test]
fn skills_invoke_matches_ts_module() {
    let fixture = fixture();
    let store: Arc<MemoryDocumentStore> = Arc::default();
    let catalog = vec![
        source(
            "review",
            "Review a diff for correctness bugs",
            "/skills/review/SKILL.md",
            REVIEW,
            false,
        ),
        source(
            "deploy",
            "Ship a release",
            "/skills/deploy/SKILL.md",
            DEPLOY,
            false,
        ),
        source(
            "private",
            "Rotate review credentials",
            "/skills/private/SKILL.md",
            PRIVATE,
            true,
        ),
        source("nested", "Nested", "relative.md", NESTED, false),
    ];
    let module = SkillsModule::new(
        store.clone(),
        Arc::new(move || Ok(catalog.clone())),
        Arc::new(|| 1000),
        None,
    );
    let host = Recorder::default();
    let mut results = Vec::new();
    for call in fixture.at("calls").as_array().unwrap() {
        let lane = call.idx(0).as_str().unwrap();
        let payload: JsonMap = call.idx(1).as_object().unwrap().clone();
        *host.fail.lock().unwrap() = call.get_index(2) == Some(&json!("fail"));
        let caller = host.caller_task_id(lane);
        results.push(
            match module.handle_with_host(
                "skills.invoke",
                &payload,
                caller.as_deref(),
                &host,
                &Signal::new(),
            ) {
                Ok(value) => json!({"ok": value}),
                Err(error) => json!({"error": error}),
            },
        );
    }
    let document = store.read().unwrap().unwrap();
    let actual = number_ids(&json!({
        "results": results,
        "spawned": *host.spawned.lock().unwrap(),
        "invocations": document.at("invocations"),
    }));
    assert_eq!(actual.at("results"), fixture.at("results"));
    assert_eq!(actual.at("spawned"), fixture.at("spawned"));
    assert_eq!(actual.at("invocations"), fixture.at("invocations"));
}

#[test]
fn skills_select_uses_locale_order() {
    // `localeCompare` (ICU) puts "_" before "-" and "~" before "$": node sorts ["my-skill", "my_skill"] to
    // ["my_skill", "my-skill"].
    let skill = |name: &str| {
        let content = format!("---\nname: {name}\ndescription: Ship it\n---\nBody.");
        source(
            name,
            "Ship it",
            &format!("/skills/{name}/SKILL.md"),
            &content,
            false,
        )
    };

    let catalog = vec![skill("my-skill"), skill("my_skill")];
    let module = SkillsModule::new(
        Arc::<MemoryDocumentStore>::default(),
        Arc::new(move || Ok(catalog.clone())),
        Arc::new(|| 1000),
        None,
    );

    let payload = json!({"query": "ship"}).as_object().unwrap().clone();
    let decision = module
        .handle("skills.select", &payload, None, &Signal::new())
        .unwrap();

    let considered: Vec<&String> = decision
        .at("considered")
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(considered, ["my_skill", "my-skill"]);
}
