use roam_core::access::Audience;
use roam_core::machine::ProtectedPaths;
use roam_core::ports::AdmittedOrigin;
use roam_data::link::WsConfig;
use roam_data::reactor::{ChordReactor, ReactorConfig};
use roam_server::http::{BASE_PREFIX, HttpRouter, OLD_BASE_PREFIX, ParsedHttpRequest, RoamHttpResponse};
use roam_server::identity::IdentityStore;
use roam_server::machine::file_stream::FileStreamScope;
use roam_server::mentions::{
    ExpandLimits, MENTIONS_LOOKUP_PATH, MENTIONS_REGISTER_SOURCE_PATH, MENTIONS_RESOLVE_PATH,
    MENTIONS_REVOKE_TARGET_PATH, MENTIONS_SOURCES_PATH, MentionKind, MentionLookupQuery, MentionRef, MentionResolution,
    MentionService, RegisterCandidateInput, SendMentionContext, TargetStatus, extract_mention_tokens,
    register_mention_routes, resolve_mentions_at_send,
};
use roam_server::origin::{HostPolicy, SharedHostPolicy, SignInLinks};
use roam_server::transfers::{HEADER_MACHINE_ID, HEADER_SIGN_IN, HEADER_WORK_LEASE, TransferService};
use serde_json::json;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use tempfile::TempDir;

fn setup_env() -> (TempDir, Arc<TransferService>, Arc<MentionService>, FileStreamScope) {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let files_root = tmp.path().join("workspace");
    let data_dir = tmp.path().join("data");
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&files_root).expect("mkdir files_root");
    fs::create_dir_all(&data_dir).expect("mkdir data");
    fs::create_dir_all(&state_dir).expect("mkdir state");

    let protected = ProtectedPaths::new(data_dir, state_dir);
    let transfers = Arc::new(TransferService::new(files_root, protected, "dev-box"));
    let mentions = Arc::new(MentionService::new(Arc::clone(&transfers)));
    let lease = transfers.next_lease_id();
    let scope = FileStreamScope {
        machine_id: "dev-box".to_owned(),
        sign_in_id: "sign-in-1".to_owned(),
        work_lease_id: lease.clone(),
    };
    transfers
        .grants()
        .issue(
            &scope.machine_id,
            &scope.sign_in_id,
            lease,
            Audience::People,
            vec!["use".to_owned()],
        )
        .expect("issue grant");
    (tmp, transfers, mentions, scope)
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
fn mentions_reference_serialization_spaces_unicode_and_duplicate_labels() {
    let (_tmp, transfers, mentions, scope) = setup_env();
    let reg = mentions.registry();

    let p1 = reg
        .upsert_candidate(RegisterCandidateInput {
            kind: MentionKind::Person,
            target_id: "person-ada-eng".to_owned(),
            display_label: "Ada Lovelace".to_owned(),
            secondary_label: Some("Engineering".to_owned()),
            workspace_hint: None,
            openable: true,
            expansion_body: Some("Ada Lovelace (Engineering, id=person-ada-eng)".to_owned()),
        })
        .expect("register ada 1");
    let p2 = reg
        .upsert_candidate(RegisterCandidateInput {
            kind: MentionKind::Person,
            target_id: "person-ada-ops".to_owned(),
            display_label: "Ada Lovelace".to_owned(),
            secondary_label: Some("Operations".to_owned()),
            workspace_hint: None,
            openable: true,
            expansion_body: Some("Ada Lovelace (Operations, id=person-ada-ops)".to_owned()),
        })
        .expect("register ada 2");
    let uni = reg
        .upsert_candidate(RegisterCandidateInput {
            kind: MentionKind::Thing,
            target_id: "thing-東京-🚀".to_owned(),
            display_label: "Q3 計画 🚀 (spaces & tabs)".to_owned(),
            secondary_label: None,
            workspace_hint: Some("tokyo".to_owned()),
            openable: true,
            expansion_body: Some("Unicode thing body: 日本語テスト 🚀".to_owned()),
        })
        .expect("register unicode thing");

    assert_ne!(p1.token, p2.token, "same-named people must have distinct opaque tokens");

    let draft = format!("Ask {} and {} about {}", p2.token, p1.token, uni.token);
    let (rendered_prompt, extracted) = extract_mention_tokens(&draft);
    assert_eq!(extracted.len(), 3);
    assert_eq!(extracted[0].target_id, "person-ada-ops");
    assert_eq!(extracted[1].target_id, "person-ada-eng");
    assert_eq!(extracted[2].target_id, "thing-東京-🚀");
    assert!(rendered_prompt.contains("@Ada Lovelace"));
    assert!(rendered_prompt.contains("@Q3 計画 🚀 (spaces & tabs)"));

    let outcome = resolve_mentions_at_send(
        reg,
        &transfers,
        &draft,
        &[],
        &SendMentionContext {
            file_scope: Some(scope),
            limits: ExpandLimits::default(),
        },
    );
    assert_eq!(outcome.refused_count, 0);
    assert_eq!(outcome.trace.len(), 3);
    assert_eq!(outcome.trace[0].target_id, "person-ada-ops");
    assert_eq!(outcome.trace[1].target_id, "person-ada-eng");
    assert_eq!(outcome.trace[2].target_id, "thing-東京-🚀");
    assert!(outcome.rendered_xml.contains("id=\"person-ada-ops\""));
    assert!(outcome.rendered_xml.contains("id=\"person-ada-eng\""));
    assert!(outcome.rendered_xml.contains("日本語テスト 🚀"));
}

#[test]
fn mentions_malicious_plugin_labels_are_sanitized_and_escaped() {
    let (_tmp, transfers, mentions, scope) = setup_env();
    let reg = mentions.registry();

    reg.register_plugin_source("acme.tickets", "Tickets <script>alert(1)</script>", "acme.plugin")
        .expect("register plugin source");
    let cand = reg
        .upsert_candidate(RegisterCandidateInput {
            kind: MentionKind::Plugin("acme.tickets".to_owned()),
            target_id: "ticket-42".to_owned(),
            display_label: "Bug \"<script>alert(1)</script>\n\u{202E}evil".to_owned(),
            secondary_label: Some("<b>bold</b>".to_owned()),
            workspace_hint: None,
            openable: true,
            expansion_body: Some("Body with </mention><script>xss()</script>".to_owned()),
        })
        .expect("register malicious candidate");

    assert!(
        !cand.display_label.contains('\u{202E}'),
        "bidi override must be stripped"
    );
    assert!(!cand.display_label.contains('\n'), "newlines must be collapsed");

    let outcome = resolve_mentions_at_send(
        reg,
        &transfers,
        &format!("Check {}", cand.token),
        &[],
        &SendMentionContext {
            file_scope: Some(scope),
            limits: ExpandLimits::default(),
        },
    );
    assert_eq!(outcome.refused_count, 0);
    assert!(
        !outcome.rendered_xml.contains("<script>"),
        "raw script tag must be escaped"
    );
    assert!(outcome.rendered_xml.contains("&lt;script&gt;"));
    assert!(outcome.rendered_xml.contains("&lt;/mention&gt;"));
}

#[test]
fn mentions_dragged_file_revoked_and_deleted_person_refuse_without_leaking() {
    let (_tmp, transfers, mentions, scope) = setup_env();
    let reg = mentions.registry();

    let secret_file = transfers.root_dir().join("notes with spaces.md");
    fs::write(&secret_file, "TOP_SECRET_FILE_CONTENT_DO_NOT_LEAK").expect("write file");

    let person = reg
        .upsert_candidate(RegisterCandidateInput {
            kind: MentionKind::Person,
            target_id: "person-deleted".to_owned(),
            display_label: "Grace Hopper".to_owned(),
            secondary_label: None,
            workspace_hint: None,
            openable: true,
            expansion_body: Some("STALE_PERSON_BIO_NEVER_EXPAND".to_owned()),
        })
        .expect("register person");

    let file_ref =
        MentionRef::new(MentionKind::Path, "notes with spaces.md", "notes with spaces.md").expect("file mention ref");
    let file_token = file_ref.encode_token().expect("encode file token");
    let draft = format!("Review {} with {}", file_token, person.token);

    // Before revocation: both expand cleanly.
    let before = resolve_mentions_at_send(
        reg,
        &transfers,
        &draft,
        &[],
        &SendMentionContext {
            file_scope: Some(scope.clone()),
            limits: ExpandLimits::default(),
        },
    );
    assert_eq!(before.refused_count, 0);
    assert!(before.rendered_xml.contains("TOP_SECRET_FILE_CONTENT_DO_NOT_LEAK"));
    assert!(before.rendered_xml.contains("STALE_PERSON_BIO_NEVER_EXPAND"));

    // Revoke file lease AND delete person before send.
    let (revoked, _) = transfers.revoke_lease(&scope.work_lease_id);
    assert!(revoked);
    assert!(reg.revoke_target(
        &MentionKind::Person,
        "person-deleted",
        TargetStatus::Deleted,
        Some("Person account was deleted".to_owned()),
    ));

    let after = resolve_mentions_at_send(
        reg,
        &transfers,
        &draft,
        &[],
        &SendMentionContext {
            file_scope: Some(scope),
            limits: ExpandLimits::default(),
        },
    );
    assert_eq!(after.refused_count, 2);
    assert!(!after.rendered_xml.contains("TOP_SECRET_FILE_CONTENT_DO_NOT_LEAK"));
    assert!(!after.rendered_xml.contains("STALE_PERSON_BIO_NEVER_EXPAND"));
    assert!(after.rendered_xml.contains("available=\"false\""));
    assert_eq!(after.refusals.len(), 2);
    assert_eq!(after.refusals[0].code.as_deref(), Some("access_revoked"));
    assert_eq!(after.refusals[1].code.as_deref(), Some("deleted"));
}

#[test]
fn mentions_context_limits_and_completion_sequence_paging() {
    let (_tmp, transfers, mentions, scope) = setup_env();
    let reg = mentions.registry();

    // Seed 10,000 candidates to verify fast paged lookup & sequence echoing.
    for i in 0..10_000usize {
        reg.upsert_candidate(RegisterCandidateInput {
            kind: MentionKind::Thing,
            target_id: format!("thing-{i:05}"),
            display_label: format!("Candidate Item {i:05}"),
            secondary_label: Some("catalog".to_owned()),
            workspace_hint: None,
            openable: true,
            expansion_body: Some("X".repeat(200)),
        })
        .expect("seed candidate");
    }

    let page1 = reg.lookup(
        &MentionLookupQuery {
            query: "Candidate Item 099".to_owned(),
            kind_filter: None,
            offset: 0,
            limit: 20,
            request_seq: 7,
        },
        Some(&scope),
    );
    assert_eq!(page1.request_seq, 7);
    assert_eq!(page1.items.len(), 20);
    assert!(page1.has_more);

    let page2 = reg.lookup(
        &MentionLookupQuery {
            query: "Candidate Item 099".to_owned(),
            kind_filter: None,
            offset: 20,
            limit: 20,
            request_seq: 8,
        },
        Some(&scope),
    );
    assert_eq!(page2.request_seq, 8);
    assert_eq!(page2.items.len(), 20);
    assert_ne!(page1.items[0].target_id, page2.items[0].target_id);

    // Context limits: max_mentions = 2, max_per_mention_bytes = 25, max_total_bytes = 40.
    let mut extras = Vec::new();
    for i in 0..4usize {
        extras.push(
            MentionRef::new(MentionKind::Thing, format!("thing-{i:05}"), format!("Item {i}")).expect("mention ref"),
        );
    }
    let outcome = resolve_mentions_at_send(
        reg,
        &transfers,
        "Check limits",
        &extras,
        &SendMentionContext {
            file_scope: Some(scope),
            limits: ExpandLimits {
                max_mentions: 2,
                max_per_mention_bytes: 25,
                max_total_bytes: 40,
                max_total_tokens: 100,
            },
        },
    );
    assert!(outcome.total_bytes <= 40, "total bytes must stay within budget");
    assert!(matches!(
        outcome.resolutions[0],
        MentionResolution::Expanded {
            truncated: true,
            bytes_used: 25,
            ..
        }
    ));
    assert!(matches!(
        outcome.resolutions[1],
        MentionResolution::Expanded {
            truncated: true,
            bytes_used: 15,
            ..
        }
    ));
    assert!(matches!(outcome.resolutions[2], MentionResolution::OverLimit { .. }));
    assert!(matches!(outcome.resolutions[3], MentionResolution::OverLimit { .. }));
}

#[test]
fn mentions_http_routes_auth_and_p4_mirror() {
    let (_tmp, transfers, mentions, scope) = setup_env();
    let identity = Arc::new(IdentityStore::open_in_memory().expect("identity"));
    let policy = SharedHostPolicy::new(HostPolicy::default(), Arc::new(SignInLinks::default()));
    let router = HttpRouter::new_with_identity(
        policy,
        ChordReactor::new(ReactorConfig::standard()),
        WsConfig::chord(),
        identity,
    );
    register_mention_routes(&router, Arc::clone(&mentions));

    let unauth = send_http(
        &router,
        "GET",
        MENTIONS_LOOKUP_PATH,
        Some("q=pi"),
        Vec::new(),
        Vec::new(),
    );
    assert_eq!(unauth.status, 403);

    let auth_headers = vec![
        (HEADER_MACHINE_ID.to_owned(), scope.machine_id),
        (HEADER_SIGN_IN.to_owned(), scope.sign_in_id),
        (HEADER_WORK_LEASE.to_owned(), scope.work_lease_id.0),
    ];

    let reg_body = serde_json::to_vec(&json!({
        "pluginKind": "acme.docs",
        "title": "Acme Docs",
        "pluginId": "acme.docs",
        "candidates": [{
            "kind": "person",
            "targetId": "p-http-1",
            "displayLabel": "Linus Torvalds",
            "expansionBody": "Kernel maintainer"
        }]
    }))
    .expect("json");
    let reg_res = send_http(
        &router,
        "POST",
        MENTIONS_REGISTER_SOURCE_PATH,
        None,
        auth_headers.clone(),
        reg_body,
    );
    assert_eq!(reg_res.status, 200);

    let legacy_lookup = format!(
        "{OLD_BASE_PREFIX}{}",
        MENTIONS_LOOKUP_PATH.strip_prefix(BASE_PREFIX).expect("prefix")
    );
    let lookup_res = send_http(
        &router,
        "GET",
        &legacy_lookup,
        Some("q=Linus&seq=42"),
        auth_headers.clone(),
        Vec::new(),
    );
    assert_eq!(lookup_res.status, 200);
    let page: serde_json::Value = serde_json::from_slice(&lookup_res.body).expect("lookup json");
    assert_eq!(page["requestSeq"], 42);
    assert_eq!(page["items"][0]["targetId"], "p-http-1");
    let token = page["items"][0]["token"].as_str().expect("token").to_owned();

    let src_res = send_http(
        &router,
        "GET",
        MENTIONS_SOURCES_PATH,
        None,
        auth_headers.clone(),
        Vec::new(),
    );
    assert_eq!(src_res.status, 200);

    let revoke_res = send_http(
        &router,
        "POST",
        MENTIONS_REVOKE_TARGET_PATH,
        None,
        auth_headers.clone(),
        serde_json::to_vec(&json!({
            "kind": "person",
            "targetId": "p-http-1",
            "deleted": false,
            "reason": "Revoked by admin"
        }))
        .expect("json"),
    );
    assert_eq!(revoke_res.status, 200);

    let resolve_res = send_http(
        &router,
        "POST",
        MENTIONS_RESOLVE_PATH,
        None,
        auth_headers,
        serde_json::to_vec(&json!({
            "draft": format!("Hi {token}"),
            "mentions": []
        }))
        .expect("json"),
    );
    assert_eq!(resolve_res.status, 200);
    let outcome: serde_json::Value = serde_json::from_slice(&resolve_res.body).expect("resolve json");
    assert_eq!(outcome["refusedCount"], 1);
    assert!(
        !outcome["renderedXml"]
            .as_str()
            .expect("xml")
            .contains("Kernel maintainer")
    );
    let _ = transfers;
}
