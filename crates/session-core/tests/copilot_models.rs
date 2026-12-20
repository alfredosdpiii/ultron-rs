//! GitHub Copilot's `filterModels` in the available snapshot (`ModelRuntime.getAvailable`, packages/ai/src/models.ts
//! `provider.filterModels?.(models, credential)`, github-copilot.ts): an OAuth credential listing
//! `availableModelIds` limits the provider's models to those; without the list every catalog model is available.
//! Private temp profile, injected environment, nothing reaches the network.


use session_core::RunEnv;
use session_core::lane;
use std::path::Path;
use std::sync::Arc;

fn env(dir: &Path, credential: ultron_json::JsonValue) -> RunEnv {
    let agent = dir.join("agent");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::write(
        agent.join("auth.json"),
        json!({ "github-copilot": credential }).to_string(),
    )
    .unwrap();
    let agent_dir = agent.display().to_string();
    RunEnv {
        cwd: dir.to_path_buf(),
        home: dir.to_path_buf(),
        var: Arc::new(move |k| (k == config::paths::ENV_AGENT_DIR).then(|| agent_dir.clone())),
        package: dir.to_path_buf(),
    }
}

fn copilot_ids(env: &RunEnv) -> Vec<String> {
    lane::available_models(env)
        .into_iter()
        .filter(|m| m.provider == "github-copilot")
        .map(|m| m.id)
        .collect()
}

#[test]
fn session_core_copilot_available_model_ids_limit_the_available_models() {
    let tmp = crate::common::tempdir().unwrap();
    let oauth = |extra: ultron_json::JsonValue| {
        let mut credential = json!({"type": "oauth", "refresh": "r", "access": "a", "expires": 4_102_444_800_000u64});
        for (k, v) in extra.as_object().unwrap().clone() {
            credential.as_object_mut().unwrap().insert(k, v);
        }
        credential
    };
    let all = copilot_ids(&env(&tmp.path().join("all"), oauth(json!({}))));
    assert!(all.len() > 3, "{all:?}");
    let listed = [all[2].clone(), all[0].clone(), "not-in-the-catalog".to_string()];
    let limited = copilot_ids(&env(
        &tmp.path().join("limited"),
        oauth(json!({ "availableModelIds": listed.to_vec() })),
    ));
    // Catalog order, only the listed ones that exist.
    assert_eq!(limited, vec![all[0].clone(), all[2].clone()]);
    // A list with a non-string entry is ignored (`every(id => typeof id === "string")`).
    let mixed = copilot_ids(&env(
        &tmp.path().join("mixed"),
        oauth(json!({ "availableModelIds": [all[0], 3] })),
    ));
    assert_eq!(mixed, all);
}
