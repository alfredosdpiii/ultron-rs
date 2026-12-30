use roam_core::ports::AdmittedOrigin;
use roam_data::link::WsConfig;
use roam_data::reactor::{ChordReactor, ReactorConfig};
use roam_server::doc_index::{
    BUILTIN_DOC_IDS, DOCS_LIST_PATH, DOCS_LIST_TOOL, DOCS_OUTLINE_PATH, DOCS_OUTLINE_TOOL, DOCS_READ_PATH,
    DOCS_READ_TOOL, DOCS_SECTION_PATH, DOCS_SECTION_TOOL, DocError, DocIndex, PROMPT_ASSEMBLE_PATH,
    PROMPT_PREVIEW_TOOL, PROMPT_TEMPLATE_EXPAND_PATH, PluginDocSource, PromptDocsService, register_doc_tools,
    register_prompt_docs_routes,
};
use roam_server::http::{BASE_PREFIX, HttpRouter, OLD_BASE_PREFIX, ParsedHttpRequest, RoamHttpResponse};
use roam_server::identity::{IdentityStore, wall_now_ms};
use roam_server::origin::{HostPolicy, SharedHostPolicy, SignInLinks};
use roam_server::prompt_sources::{
    DEFAULT_MAX_SOURCE_BYTES, InstructionEntry, MachineTarget, PluginGuidanceEntry, PromptAssembler,
    PromptAssemblyRequest, PromptSourceKind, PromptSwitches, SkippedReason, TrustLabel,
};
use roam_server::turn::{
    DefaultToolAuthorizer, EpochFence, RoamSessionStorage, SessionAccessContext, ThingToolRegistry, ToolCallOutcome,
    ToolCallRequest, ToolDispatcher,
};
use serde_json::{Value, json};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use tempfile::TempDir;
use tokio::sync::watch;

fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write file");
}

fn base_target(root: &Path) -> MachineTarget {
    let server_home = root.join("server_home");
    let machine_home = root.join("machine_home");
    let repo = root.join("repo");
    let working_dir = repo.join("packages").join("app");
    fs::create_dir_all(&server_home).expect("server home");
    fs::create_dir_all(&machine_home).expect("machine home");
    fs::create_dir_all(&working_dir).expect("working dir");
    MachineTarget {
        machine_id: "remote-box-1".to_owned(),
        server_home,
        machine_home,
        working_dir,
        git_root: Some(repo),
        is_remote: true,
        project_trusted: true,
    }
}

fn base_request(target: MachineTarget) -> PromptAssemblyRequest {
    PromptAssemblyRequest {
        target,
        system_instruction: Some("You are Roam.".to_owned()),
        workspace_instructions: Vec::new(),
        plugin_guidance: Vec::new(),
        switches: PromptSwitches::default(),
        invoked_skills: Vec::new(),
        token_budget: None,
        max_file_bytes: DEFAULT_MAX_SOURCE_BYTES,
    }
}

fn send_http(
    router: &HttpRouter,
    method: &str,
    path: &str,
    query: Option<&str>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
) -> RoamHttpResponse {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080);
    let raw_target = match query {
        Some(q) => format!("{path}?{q}"),
        None => path.to_owned(),
    };
    let req = ParsedHttpRequest {
        method: method.to_owned(),
        raw_target,
        path: path.to_owned(),
        query: query.map(str::to_owned),
        version: "HTTP/1.1".to_owned(),
        headers,
        body,
        leftover: Vec::new(),
    };
    let admitted = AdmittedOrigin {
        host: "127.0.0.1:8080".to_owned(),
        origin: "http://127.0.0.1:8080".to_owned(),
    };
    router.dispatch_http(req, admitted, addr, addr)
}

#[test]
fn golden_prompt_order_origin_tagging_and_remote_home() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let target = base_target(tmp.path());

    write_file(&target.server_home.join(".config/pi/AGENTS.md"), b"server-global-rule");
    write_file(&target.machine_home.join(".config/pi/AGENTS.md"), b"remote-home-rule");
    write_file(
        &target.git_root.as_ref().expect("git root").join("AGENTS.md"),
        b"repo-root-rule",
    );
    write_file(
        &target.working_dir.parent().expect("packages").join("AGENTS.md"),
        b"packages-rule",
    );
    write_file(&target.working_dir.join("AGENTS.md"), b"leaf-app-rule");
    write_file(
        &target.working_dir.join(".pi/skills/deploy/SKILL.md"),
        b"---\nname: deploy\ndescription: Deploy safely\n---\nRun deploy checklist.",
    );

    let mut req = base_request(target);
    req.workspace_instructions = vec![
        InstructionEntry {
            id: "ws-b".to_owned(),
            name: "Second".to_owned(),
            text: "second instruction".to_owned(),
            scope_rank: 2,
            disabled: false,
            revision: 1,
        },
        InstructionEntry {
            id: "ws-a".to_owned(),
            name: "First".to_owned(),
            text: "first instruction".to_owned(),
            scope_rank: 1,
            disabled: false,
            revision: 1,
        },
    ];
    req.invoked_skills = vec!["deploy".to_owned()];
    req.plugin_guidance = vec![
        PluginGuidanceEntry {
            plugin_id: "pi.zeta".to_owned(),
            title: "Zeta".to_owned(),
            text: "zeta guidance".to_owned(),
            trust: TrustLabel::PluginInstalled,
            active: true,
            revision: 1,
        },
        PluginGuidanceEntry {
            plugin_id: "pi.docs".to_owned(),
            title: "Docs".to_owned(),
            text: "docs guidance".to_owned(),
            trust: TrustLabel::PluginBuiltin,
            active: true,
            revision: 1,
        },
    ];

    let assembler = PromptAssembler::default();
    let first = assembler.assemble(&req);
    assert!(!first.cache_hit);

    let kinds: Vec<PromptSourceKind> = first.segments.iter().map(|s| s.origin.kind).collect();
    assert_eq!(
        kinds,
        vec![
            PromptSourceKind::SystemInstruction,
            PromptSourceKind::WorkspaceInstruction,
            PromptSourceKind::WorkspaceInstruction,
            PromptSourceKind::AgentsFile,
            PromptSourceKind::AgentsFile,
            PromptSourceKind::AgentsFile,
            PromptSourceKind::AgentsFile,
            PromptSourceKind::AgentsFile,
            PromptSourceKind::SkillCatalog,
            PromptSourceKind::SkillInvocation,
            PromptSourceKind::PluginGuidance,
            PromptSourceKind::PluginGuidance,
        ]
    );

    assert_eq!(first.segments[0].origin.trust, TrustLabel::System);
    assert_eq!(first.segments[1].origin.source_id, "ws-a");
    assert_eq!(first.segments[2].origin.source_id, "ws-b");
    assert_eq!(first.segments[3].origin.trust, TrustLabel::GlobalUser);
    assert!(first.segments[3].content.contains("server-global-rule"));
    assert_eq!(first.segments[4].origin.trust, TrustLabel::MachineGlobal);
    assert!(first.segments[4].content.contains("remote-home-rule"));
    assert!(first.segments[5].content.contains("repo-root-rule"));
    assert!(first.segments[6].content.contains("packages-rule"));
    assert!(first.segments[7].content.contains("leaf-app-rule"));
    assert_eq!(first.segments[10].origin.plugin_id.as_deref(), Some("pi.docs"));
    assert_eq!(first.segments[11].origin.plugin_id.as_deref(), Some("pi.zeta"));

    let second = assembler.assemble(&req);
    assert!(second.cache_hit);
    assert_eq!(first.rendered, second.rendered);
    assert_eq!(first.fingerprint, second.fingerprint);
}

#[test]
fn disable_override_precedence_and_non_utf8_refusal() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let target = base_target(tmp.path());

    write_file(&target.working_dir.join("AGENTS.override.md"), b"override-wins");
    write_file(&target.working_dir.join("AGENTS.md"), b"shadowed-agents");
    write_file(
        &target.git_root.as_ref().expect("git root").join("AGENTS.md"),
        &[0xff, 0xfe, 0x80, 0x81],
    );

    let mut req = base_request(target);
    req.workspace_instructions = vec![InstructionEntry {
        id: "inherited-1".to_owned(),
        name: "Inherited".to_owned(),
        text: "must-not-appear".to_owned(),
        scope_rank: 1,
        disabled: false,
        revision: 1,
    }];
    req.switches.override_instructions = Some(vec![
        InstructionEntry {
            id: "place-active".to_owned(),
            name: "Place Active".to_owned(),
            text: "place-override-body".to_owned(),
            scope_rank: 1,
            disabled: false,
            revision: 2,
        },
        InstructionEntry {
            id: "place-disabled".to_owned(),
            name: "Place Disabled".to_owned(),
            text: "secret-disabled-body".to_owned(),
            scope_rank: 2,
            disabled: true,
            revision: 2,
        },
    ]);
    req.plugin_guidance = vec![PluginGuidanceEntry {
        plugin_id: "acme.muted".to_owned(),
        title: "Muted".to_owned(),
        text: "muted-plugin-text".to_owned(),
        trust: TrustLabel::PluginInstalled,
        active: true,
        revision: 1,
    }];
    req.switches.disabled_plugins.insert("acme.muted".to_owned());

    let assembled = PromptAssembler::default().assemble(&req);
    assert!(assembled.rendered.contains("override-wins"));
    assert!(assembled.rendered.contains("place-override-body"));
    assert!(!assembled.rendered.contains("shadowed-agents"));
    assert!(!assembled.rendered.contains("must-not-appear"));
    assert!(!assembled.rendered.contains("secret-disabled-body"));
    assert!(!assembled.rendered.contains("muted-plugin-text"));

    assert!(assembled.diagnostics.iter().any(|d| d.reason == SkippedReason::NonUtf8));
    assert!(
        assembled
            .diagnostics
            .iter()
            .any(|d| d.reason == SkippedReason::Overridden)
    );
    assert!(
        assembled
            .diagnostics
            .iter()
            .any(|d| d.source_id == "place-disabled" && d.reason == SkippedReason::Disabled)
    );
    assert!(
        assembled
            .diagnostics
            .iter()
            .any(|d| d.source_id == "acme.muted" && d.reason == SkippedReason::Disabled)
    );
}

#[test]
fn skill_collisions_model_invocation_disabled_and_explicit_invocation() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let target = base_target(tmp.path());

    write_file(
        &target.working_dir.join(".pi/skills/audit/SKILL.md"),
        b"---\nname: audit\ndescription: Project audit skill\n---\nPROJECT_AUDIT_BODY",
    );
    write_file(
        &target.machine_home.join(".config/pi/skills/audit/SKILL.md"),
        b"---\nname: audit\ndescription: Home audit skill\n---\nHOME_AUDIT_BODY",
    );
    write_file(
        &target.working_dir.join(".pi/skills/manual/SKILL.md"),
        b"---\nname: manual\ndescription: Manual only\ndisable-model-invocation: true\n---\nMANUAL_BODY",
    );
    write_file(
        &target.working_dir.join(".pi/skills/banned/SKILL.md"),
        b"---\nname: banned\ndescription: Banned\n---\nBANNED_BODY",
    );

    let mut req = base_request(target);
    req.switches.disabled_skills.insert("banned".to_owned());
    req.invoked_skills = vec!["audit".to_owned(), "manual".to_owned(), "banned".to_owned()];

    let assembled = PromptAssembler::default().assemble(&req);
    assert!(assembled.rendered.contains("Project audit skill"));
    assert!(assembled.rendered.contains("PROJECT_AUDIT_BODY"));
    assert!(!assembled.rendered.contains("HOME_AUDIT_BODY"));
    assert!(assembled.rendered.contains("MANUAL_BODY"));
    assert!(!assembled.rendered.contains("BANNED_BODY"));

    let catalog = assembled
        .segments
        .iter()
        .find(|s| s.origin.kind == PromptSourceKind::SkillCatalog)
        .expect("catalog segment");
    assert!(catalog.content.contains("audit"));
    assert!(!catalog.content.contains("manual"));

    assert!(
        assembled
            .diagnostics
            .iter()
            .any(|d| d.source_id == "audit" && d.reason == SkippedReason::Collision)
    );
    assert!(
        assembled
            .diagnostics
            .iter()
            .any(|d| d.source_id == "manual" && d.reason == SkippedReason::ModelInvocationDisabled)
    );
    assert!(
        assembled
            .diagnostics
            .iter()
            .any(|d| d.source_id == "banned" && d.reason == SkippedReason::Disabled)
    );
}

#[test]
fn command_template_interpolation_and_single_pass_safety() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let target = base_target(tmp.path());

    write_file(
        &target.working_dir.join(".pi/prompts/release.md"),
        b"---\ndescription: Cut release\nargument-hint: <ver> [env]\n---\nVersion=$1 Env=${2:-staging} Rest=${@:2} All=$ARGUMENTS",
    );
    write_file(
        &target.machine_home.join(".config/pi/prompts/release.md"),
        b"---\ndescription: Home release\n---\nHOME_SHADOWED",
    );

    let req = base_request(target);
    let assembler = PromptAssembler::default();

    let default_env = assembler.expand_template(&req, "/release v1.2.3");
    assert!(default_env.matched);
    assert_eq!(default_env.template_name.as_deref(), Some("release"));
    assert_eq!(default_env.text, "Version=v1.2.3 Env=staging Rest= All=v1.2.3");

    let injection = assembler.expand_template(&req, "/release \"$ARGUMENTS\" prod extra");
    assert!(injection.matched);
    assert_eq!(
        injection.text,
        "Version=$ARGUMENTS Env=prod Rest=prod extra All=\"$ARGUMENTS\" prod extra"
    );
}

#[test]
fn token_budget_truncation_is_deterministic_and_utf8_safe() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let target = base_target(tmp.path());
    write_file(
        &target.working_dir.join("AGENTS.md"),
        "日本語の指示テキスト — ".repeat(80).as_bytes(),
    );

    let mut req = base_request(target);
    req.token_budget = Some(25);
    req.plugin_guidance = vec![PluginGuidanceEntry {
        plugin_id: "pi.docs".to_owned(),
        title: "Docs".to_owned(),
        text: "overflow guidance".to_owned(),
        trust: TrustLabel::PluginBuiltin,
        active: true,
        revision: 1,
    }];

    let assembled = PromptAssembler::default().assemble(&req);
    assert!(assembled.truncated);
    assert!(assembled.total_tokens <= 25);
    assert!(
        assembled
            .diagnostics
            .iter()
            .any(|d| d.reason == SkippedReason::BudgetExhausted)
    );
}

#[test]
fn docs_index_topics_recipes_outline_section_traversal_and_freshness() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let index = DocIndex::new(4096);

    let initial = index.list(None, false);
    for id in BUILTIN_DOC_IDS {
        assert!(initial.iter().any(|d| d.id == *id), "missing builtin doc {id}");
    }

    for bad in [
        "../secret",
        "pi:../secret",
        "acme.plug:../README",
        "acme.plug:sub/nested",
        "/etc/passwd",
        "acme.plug:%2e%2e",
        "acme.plug:bad\0name",
    ] {
        assert!(
            matches!(index.read(bad, None), Err(DocError::InvalidTopicPath { .. })),
            "expected InvalidTopicPath for {bad:?}"
        );
    }

    let plugin_root = tmp.path().join("acme_plugin");
    let outside_secret = tmp.path().join("outside_secret.md");
    write_file(&outside_secret, b"# Secret\nDo not leak.");
    write_file(
        &plugin_root.join("README.md"),
        b"# Acme Plugin\n\nIntro paragraph.\n\n## Setup\n\nRun setup v1.\n\n```md\n## Fake Heading Inside Fence\n```\n\n## Usage\n\nUse it daily.\n",
    );
    write_file(
        &plugin_root.join("docs/guide.md"),
        b"# Guide\n\n## Alpha\n\nAlpha body.\n",
    );
    write_file(&plugin_root.join("docs/huge.md"), &"x".repeat(8192).into_bytes());
    write_file(&plugin_root.join("docs/binary.md"), &[0xff, 0xfe, 0x00, 0x80]);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_secret, plugin_root.join("docs/escape.md")).expect("symlink");
    }

    index.register_plugin(PluginDocSource {
        plugin_id: "acme.demo".to_owned(),
        title: "Acme Demo".to_owned(),
        description: "Demo plugin".to_owned(),
        root_dir: plugin_root.clone(),
        active: false,
    });
    assert!(!index.list(None, false).iter().any(|d| d.id == "acme.demo"));
    assert!(matches!(index.read("acme.demo", None), Err(DocError::NotFound { .. })));

    assert!(index.set_plugin_active("acme.demo", true));
    let active_list = index.list(None, false);
    assert!(active_list.iter().any(|d| d.id == "acme.demo"));
    assert!(active_list.iter().any(|d| d.id == "acme.demo:guide"));
    assert!(!active_list.iter().any(|d| d.id == "acme.demo:escape"));

    let outline = index.outline("acme.demo").expect("outline");
    let titles: Vec<&str> = outline.headings.iter().map(|h| h.title.as_str()).collect();
    assert_eq!(titles, vec!["Acme Plugin", "Setup", "Usage"]);

    let sec = index.section("acme.demo", "Setup").expect("section");
    assert!(sec.content.contains("Run setup v1."));
    assert!(!sec.content.contains("Use it daily."));

    let missing = index.section("acme.demo", "Nonexistent");
    assert!(matches!(
        missing,
        Err(DocError::MissingHeading { ref available, .. }) if available.contains(&"Setup".to_owned())
    ));

    assert!(matches!(
        index.read("acme.demo:huge", None),
        Err(DocError::ExcessiveSize { .. })
    ));
    assert!(matches!(
        index.read("acme.demo:binary", None),
        Err(DocError::NonUtf8 { .. })
    ));
    #[cfg(unix)]
    assert!(matches!(
        index.read("acme.demo:escape", None),
        Err(DocError::InvalidTopicPath { .. })
    ));

    let first_read = index.read("acme.demo", None).expect("read 1");
    let cached_read = index.read("acme.demo", None).expect("read 2");
    assert!(cached_read.cache_hit);
    write_file(
        &plugin_root.join("README.md"),
        b"# Acme Plugin\n\n## Setup\n\nRun setup v2 updated.\n",
    );
    let updated_sec = index.section("acme.demo", "Setup").expect("updated section");
    assert!(updated_sec.content.contains("Run setup v2 updated."));
    assert_ne!(first_read.revision, updated_sec.revision);
}

#[tokio::test]
async fn doc_tools_registered_on_thing_tool_registry_and_callable() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let target = base_target(tmp.path());
    write_file(&target.working_dir.join("AGENTS.md"), b"tool-preview-rule");

    let authorizer = Arc::new(DefaultToolAuthorizer::new());
    let registry = ThingToolRegistry::new(authorizer);
    let docs = Arc::new(DocIndex::default());
    let prompt = Arc::new(PromptAssembler::default());
    register_doc_tools(&registry, docs, prompt).expect("register doc tools");

    let fence = Arc::new(EpochFence::new(1));
    let storage = RoamSessionStorage::open_in_memory("s-1", ".", 1, fence).expect("storage");
    let (_tx, cancel) = watch::channel(false);

    let list_outcome = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "c-list".to_owned(),
                turn_id: "t-1".to_owned(),
                session_id: "s-1".to_owned(),
                tool_name: DOCS_LIST_TOOL.to_owned(),
                arguments: json!({ "prefix": "pi:recipe/" }),
                caller_access: SessionAccessContext::default(),
                deadline_ms: Some(5_000),
            },
            cancel.clone(),
        )
        .await;
    match list_outcome {
        ToolCallOutcome::Succeeded { output, .. } => {
            let arr = output["docs"].as_array().expect("docs array");
            assert_eq!(arr.len(), 3);
        }
        other => panic!("unexpected docs_list outcome: {other:?}"),
    }

    let sec_outcome = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "c-sec".to_owned(),
                turn_id: "t-1".to_owned(),
                session_id: "s-1".to_owned(),
                tool_name: DOCS_SECTION_TOOL.to_owned(),
                arguments: json!({ "doc": "pi:prompt", "section": "Golden Order" }),
                caller_access: SessionAccessContext::default(),
                deadline_ms: Some(5_000),
            },
            cancel.clone(),
        )
        .await;
    match sec_outcome {
        ToolCallOutcome::Succeeded { output, .. } => {
            let content = output["content"].as_str().expect("section content");
            assert!(content.contains("Golden Order"));
            assert!(!content.contains("Caching and Disabling"));
        }
        other => panic!("unexpected docs_section outcome: {other:?}"),
    }

    let preview_outcome = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "c-preview".to_owned(),
                turn_id: "t-1".to_owned(),
                session_id: "s-1".to_owned(),
                tool_name: PROMPT_PREVIEW_TOOL.to_owned(),
                arguments: serde_json::to_value(base_request(target)).expect("json req"),
                caller_access: SessionAccessContext::default(),
                deadline_ms: Some(5_000),
            },
            cancel,
        )
        .await;
    match preview_outcome {
        ToolCallOutcome::Succeeded { output, .. } => {
            assert!(
                output["rendered"]
                    .as_str()
                    .expect("rendered")
                    .contains("tool-preview-rule")
            );
        }
        other => panic!("unexpected prompt_preview outcome: {other:?}"),
    }

    assert!(registry.definition(DOCS_READ_TOOL).is_some());
    assert!(registry.definition(DOCS_OUTLINE_TOOL).is_some());
}

#[test]
fn live_real_surface_http_e2e_edit_agents_template_and_named_section() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let target = base_target(tmp.path());
    let agents_path = target.working_dir.join("AGENTS.md");
    write_file(&agents_path, b"RULE_VERSION_1");
    write_file(
        &target.working_dir.join(".pi/prompts/review.md"),
        b"---\ndescription: Review PR\n---\nInspect $1 carefully (${2:-normal}).",
    );

    let identity = Arc::new(IdentityStore::open_in_memory().expect("identity"));
    let now = wall_now_ms();
    let _owner = identity.ensure_owner("Owner", now).expect("ensure owner");
    let (_id, link_tok, _exp) = identity.mint_owner_link(now).expect("mint owner link");
    let issued = identity
        .redeem_owner_link(&link_tok, "test-client", now)
        .expect("redeem owner link");
    let bearer = issued.token.as_str().to_owned();
    let policy = SharedHostPolicy::new(HostPolicy::default(), Arc::new(SignInLinks::default()));
    let router = HttpRouter::new_with_identity(
        policy,
        ChordReactor::new(ReactorConfig::standard()),
        WsConfig::chord(),
        Arc::clone(&identity),
    );
    let service = Arc::new(PromptDocsService::default());
    register_prompt_docs_routes(&router, Arc::clone(&identity), Arc::clone(&service));

    let unauth = send_http(&router, "GET", DOCS_LIST_PATH, None, Vec::new(), Vec::new());
    assert_eq!(unauth.status, 401);

    let auth_headers = vec![("Authorization".to_owned(), format!("Bearer {bearer}"))];
    let req = base_request(target);
    let body = serde_json::to_vec(&req).expect("req json");

    let res1 = send_http(
        &router,
        "POST",
        PROMPT_ASSEMBLE_PATH,
        None,
        auth_headers.clone(),
        body.clone(),
    );
    assert_eq!(res1.status, 200);
    let v1: Value = serde_json::from_slice(&res1.body).expect("v1 json");
    assert!(v1["rendered"].as_str().expect("rendered").contains("RULE_VERSION_1"));
    assert_eq!(v1["cacheHit"], false);

    write_file(&agents_path, b"RULE_VERSION_2_LIVE_EDIT");

    let res2 = send_http(
        &router,
        "POST",
        PROMPT_ASSEMBLE_PATH,
        None,
        auth_headers.clone(),
        body.clone(),
    );
    assert_eq!(res2.status, 200);
    let v2: Value = serde_json::from_slice(&res2.body).expect("v2 json");
    assert!(
        v2["rendered"]
            .as_str()
            .expect("rendered")
            .contains("RULE_VERSION_2_LIVE_EDIT")
    );
    assert!(!v2["rendered"].as_str().expect("rendered").contains("RULE_VERSION_1"));
    assert_eq!(v2["cacheHit"], false);

    let res3 = send_http(&router, "POST", PROMPT_ASSEMBLE_PATH, None, auth_headers.clone(), body);
    assert_eq!(res3.status, 200);
    let v3: Value = serde_json::from_slice(&res3.body).expect("v3 json");
    assert_eq!(v3["cacheHit"], true);
    assert_eq!(v3["fingerprint"], v2["fingerprint"]);

    let p4_expand = format!(
        "{OLD_BASE_PREFIX}{}",
        PROMPT_TEMPLATE_EXPAND_PATH.strip_prefix(BASE_PREFIX).expect("prefix")
    );
    let expand_body = serde_json::to_vec(&json!({
        "request": req,
        "input": "/review PR-35 thorough"
    }))
    .expect("expand body");
    let exp_res = send_http(&router, "POST", &p4_expand, None, auth_headers.clone(), expand_body);
    assert_eq!(exp_res.status, 200);
    let exp_val: Value = serde_json::from_slice(&exp_res.body).expect("exp json");
    assert_eq!(exp_val["matched"], true);
    assert_eq!(exp_val["text"], "Inspect PR-35 carefully (thorough).");

    let list_res = send_http(&router, "GET", DOCS_LIST_PATH, None, auth_headers.clone(), Vec::new());
    assert_eq!(list_res.status, 200);
    let list_val: Value = serde_json::from_slice(&list_res.body).expect("list json");
    assert!(
        list_val["docs"]
            .as_array()
            .expect("docs")
            .iter()
            .any(|d| d["id"] == "pi:pi-roam")
    );

    let outline_res = send_http(
        &router,
        "GET",
        DOCS_OUTLINE_PATH,
        Some("doc=pi:pi-roam"),
        auth_headers.clone(),
        Vec::new(),
    );
    assert_eq!(outline_res.status, 200);

    let p4_section = format!(
        "{OLD_BASE_PREFIX}{}",
        DOCS_SECTION_PATH.strip_prefix(BASE_PREFIX).expect("prefix")
    );
    let sec_res = send_http(
        &router,
        "GET",
        &p4_section,
        Some("doc=pi:pi-roam&section=Architecture"),
        auth_headers.clone(),
        Vec::new(),
    );
    assert_eq!(sec_res.status, 200);
    let sec_val: Value = serde_json::from_slice(&sec_res.body).expect("sec json");
    let sec_content = sec_val["content"].as_str().expect("section text");
    assert!(sec_content.contains("## Architecture"));
    assert!(!sec_content.contains("## Docs Navigation"));

    let bad_res = send_http(
        &router,
        "GET",
        DOCS_READ_PATH,
        Some("doc=../etc/passwd"),
        auth_headers,
        Vec::new(),
    );
    assert_eq!(bad_res.status, 400);
}

#[test]
fn perf_warm_prompt_assembly_100_skills_20_ancestors() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let server_home = tmp.path().join("srv_home");
    let machine_home = tmp.path().join("mach_home");
    let repo_root = tmp.path().join("repo");
    fs::create_dir_all(&server_home).expect("srv");
    fs::create_dir_all(&machine_home).expect("mach");

    let mut cur = repo_root.clone();
    for depth in 0..20 {
        if depth > 0 {
            cur = cur.join(format!("d{depth:02}"));
        }
        write_file(
            &cur.join("AGENTS.md"),
            format!("Ancestor rule at depth {depth}").as_bytes(),
        );
    }

    for idx in 0..100 {
        write_file(
            &cur.join(format!(".pi/skills/skill-{idx:03}/SKILL.md")),
            format!("---\nname: skill-{idx:03}\ndescription: Skill number {idx}\n---\nBody {idx}").as_bytes(),
        );
    }

    let req = base_request(MachineTarget {
        machine_id: "perf-box".to_owned(),
        server_home,
        machine_home,
        working_dir: cur,
        git_root: Some(repo_root),
        is_remote: false,
        project_trusted: true,
    });

    let assembler = PromptAssembler::default();
    let cold = assembler.assemble(&req);
    assert!(!cold.cache_hit);
    let agents_count = cold
        .segments
        .iter()
        .filter(|s| s.origin.kind == PromptSourceKind::AgentsFile)
        .count();
    assert_eq!(agents_count, 20);

    let mut samples_us = Vec::with_capacity(50);
    for _ in 0..50 {
        let t0 = Instant::now();
        let warm = assembler.assemble(&req);
        let elapsed_us = t0.elapsed().as_micros() as u64;
        assert!(warm.cache_hit);
        samples_us.push(elapsed_us);
    }
    samples_us.sort_unstable();
    let p50_ms = samples_us[samples_us.len() / 2] as f64 / 1000.0;
    let p95_idx = ((samples_us.len() * 95) / 100).min(samples_us.len() - 1);
    let p95_ms = samples_us[p95_idx] as f64 / 1000.0;
    eprintln!(
        "PR-35 warm prompt assembly (100 skills, 20 AGENTS.md ancestors): p50={p50_ms:.3} ms, p95={p95_ms:.3} ms (cap 150.0 ms)"
    );
    assert!(
        p95_ms <= 150.0,
        "warm prompt assembly p95 {p95_ms:.3} ms exceeded 150.0 ms cap"
    );
}
