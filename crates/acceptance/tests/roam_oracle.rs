use serde_json::{Map, Value, json};
use std::path::PathBuf;
use ultron_acceptance::roam_oracle::{
    ActorRole, DiffOutcome, DivergenceKind, FlagOrigin, LedgerError, ParityLedger, ParityPin, PluginFacet,
    ROAM_UPSTREAM_SHA, RedactionRule, TraceCase, TraceEvent, ULTRON_BASE_SHA, compare_traces, normalize_event,
    normalize_trace, verify_case,
};

fn ledger_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("scripts/roam-parity/ledger.json")
}

fn event(
    kind: &str,
    role: Option<ActorRole>,
    http_status: Option<u16>,
    ws_close_code: Option<u16>,
    denial_code: Option<&str>,
    payload: Value,
) -> TraceEvent {
    TraceEvent {
        kind: kind.to_owned(),
        actor_role: role,
        http_status,
        ws_close_code,
        denial_code: denial_code.map(str::to_owned),
        payload,
    }
}

#[test]
fn redaction_strips_secrets_and_ephemera_idempotently() {
    let rules = RedactionRule::default_suite();
    let dir = tempfile::tempdir_in(jsrt::fs::temp_dir()).expect("tempdir");
    let dir_str = dir.path().display().to_string();
    let mac_tmp = ["/", "var", "/folders/ab/cd/T/roam-cache/state.json"].concat();
    let raw = event(
        "http.response",
        Some(ActorRole::Owner),
        Some(200),
        None,
        None,
        json!({
            "header": "Authorization: Bearer sk_live_top_secret_token_999",
            "owner_url": "http://127.0.0.1:54321/?token=owner_magic_abc123#token=frag_xyz789",
            "vault_key": "vault-super-secret-value",
            "api_secret": "never-leak-this-secret",
            "cmd": format!("ultron-roam start --dir {dir_str}/data --host 127.0.0.1"),
            "state_path": mac_tmp,
            "created_at": "2026-12-29T01:25:13.456Z",
            "mtime_ms": 1_798_493_111_915_u64,
            "request_uuid": "550e8400-e29b-41d4-a716-446655440000",
            "nonce": "nonce_9876543210",
            "status": "ok",
            "role": "owner"
        }),
    );

    let once = normalize_event(&raw, &rules);
    let twice = normalize_event(&once, &rules);
    assert_eq!(once, twice, "normalization must be strictly idempotent");

    let serialized = serde_json::to_string(&once).expect("serialize normalized event");
    for leaked in [
        "sk_live_top_secret_token_999",
        "owner_magic_abc123",
        "frag_xyz789",
        "vault-super-secret-value",
        "never-leak-this-secret",
        "54321",
        dir_str.as_str(),
        "roam-cache",
        "2026-12-29T01:25:13.456Z",
        "550e8400-e29b-41d4-a716-446655440000",
        "nonce_9876543210",
    ] {
        assert!(
            !serialized.contains(leaked),
            "normalized trace leaked raw sensitive/ephemeral token `{leaked}`: {serialized}"
        );
    }

    assert_eq!(once.http_status, Some(200));
    assert_eq!(once.actor_role, Some(ActorRole::Owner));
    assert_eq!(once.payload["status"], json!("ok"));
    assert_eq!(once.payload["role"], json!("owner"));
}

#[test]
fn comparator_matches_equivalent_traces_with_different_ephemera() {
    let rules = RedactionRule::default_suite();
    let dir_a = ["/", "tmp", "/roam-a/data"].concat();
    let dir_b = ["/", "tmp", "/roam-b/data"].concat();
    let expected = vec![event(
        "http.response",
        Some(ActorRole::Owner),
        Some(200),
        None,
        None,
        json!({
            "link": "http://localhost:41111/?token=secret_run_a",
            "dir": dir_a,
            "id": "11111111-1111-4111-8111-111111111111",
            "ts": "2026-12-29T00:00:01Z",
            "nullable_field": null
        }),
    )];
    let actual = vec![event(
        "http.response",
        Some(ActorRole::Owner),
        Some(200),
        None,
        None,
        json!({
            "link": "http://localhost:52222/?token=secret_run_b",
            "dir": dir_b,
            "id": "22222222-2222-4222-8222-222222222222",
            "ts": "2026-12-29T23:59:59Z",
            "nullable_field": null
        }),
    )];

    let case = TraceCase {
        pin: ParityPin::roam_v1_12(),
        seed: 7,
        actor: ActorRole::Owner,
        action: "start".to_owned(),
        expected,
        normalizers: rules,
    };
    assert_eq!(verify_case(&case, &actual), DiffOutcome::Match);
}

#[test]
fn comparator_distinguishes_null_from_missing_key_and_preserves_order() {
    let rules = RedactionRule::default_suite();
    let with_null = vec![event(
        "plugin.list",
        Some(ActorRole::Owner),
        Some(200),
        None,
        None,
        json!({ "lock": null }),
    )];
    let with_missing = vec![event(
        "plugin.list",
        Some(ActorRole::Owner),
        Some(200),
        None,
        None,
        json!({}),
    )];

    match compare_traces(&with_null, &with_missing, &rules) {
        DiffOutcome::Diverged(div) => {
            assert_eq!(div.kind, DivergenceKind::MissingKey);
            assert_eq!(div.path, "events[0].payload.lock");
            assert_eq!(div.expected, "null");
            assert_eq!(div.actual, "<missing>");
        }
        DiffOutcome::Match => panic!("null vs missing key must diverge"),
    }

    let first = event("step.one", None, Some(200), None, None, json!({"n": 1}));
    let second = event("step.two", None, Some(200), None, None, json!({"n": 2}));
    match compare_traces(&[first.clone(), second.clone()], &[second, first], &rules) {
        DiffOutcome::Diverged(div) => {
            assert_eq!(div.kind, DivergenceKind::OrderOrKindMismatch);
            assert_eq!(div.path, "events[0].kind");
        }
        DiffOutcome::Match => panic!("swapped event order must diverge"),
    }
}

#[test]
fn comparator_rejects_wrong_role_flipped_denial_and_ws_close_code() {
    let rules = RedactionRule::default_suite();
    let denied = vec![event(
        "auth.check",
        Some(ActorRole::Guest),
        Some(403),
        Some(4403),
        Some("FORBIDDEN_ROLE"),
        json!({ "denial_code": "FORBIDDEN_ROLE", "allowed": false }),
    )];

    let wrong_role = vec![event(
        "auth.check",
        Some(ActorRole::Owner),
        Some(403),
        Some(4403),
        Some("FORBIDDEN_ROLE"),
        json!({ "denial_code": "FORBIDDEN_ROLE", "allowed": false }),
    )];
    match compare_traces(&denied, &wrong_role, &rules) {
        DiffOutcome::Diverged(div) => {
            assert_eq!(div.kind, DivergenceKind::RoleMismatch);
            assert_eq!(div.path, "events[0].actor_role");
        }
        DiffOutcome::Match => panic!("mismatched role must diverge"),
    }

    let flipped_denial = vec![event(
        "auth.check",
        Some(ActorRole::Guest),
        Some(403),
        Some(4403),
        None,
        json!({ "denial_code": "FORBIDDEN_ROLE", "allowed": false }),
    )];
    match compare_traces(&denied, &flipped_denial, &rules) {
        DiffOutcome::Diverged(div) => {
            assert_eq!(div.kind, DivergenceKind::DenialMismatch);
            assert_eq!(div.path, "events[0].denial_code");
        }
        DiffOutcome::Match => panic!("flipped denial must diverge"),
    }

    let wrong_ws_close = vec![event(
        "auth.check",
        Some(ActorRole::Guest),
        Some(403),
        Some(1000),
        Some("FORBIDDEN_ROLE"),
        json!({ "denial_code": "FORBIDDEN_ROLE", "allowed": false }),
    )];
    match compare_traces(&denied, &wrong_ws_close, &rules) {
        DiffOutcome::Diverged(div) => {
            assert_eq!(div.kind, DivergenceKind::WsCloseCodeMismatch);
            assert_eq!(div.path, "events[0].ws_close_code");
        }
        DiffOutcome::Match => panic!("changed ws close code must diverge"),
    }
}

#[test]
fn parity_ledger_loads_and_validates_all_44_plugins_25_commands_and_22_flags() {
    let ledger = ParityLedger::from_file(ledger_path()).expect("load scripts/roam-parity/ledger.json");
    ledger.validate().expect("ledger must validate cleanly");

    assert_eq!(ledger.pin.upstream_sha, ROAM_UPSTREAM_SHA);
    assert_eq!(ledger.pin.ultron_base_sha, ULTRON_BASE_SHA);
    assert_eq!(ledger.plugins.len(), 44);
    assert_eq!(ledger.cli_commands.len(), 25);
    assert_eq!(ledger.cli_flags.len(), 22);
    assert_eq!(
        ledger.co_located_cycle_pairs,
        vec![["pi.chrome".to_owned(), "pi.things".to_owned()]]
    );

    let chrome = ledger
        .plugins
        .iter()
        .find(|p| p.name == "pi.chrome")
        .expect("pi.chrome in ledger");
    assert_eq!(chrome.facets, vec![PluginFacet::S, PluginFacet::B]);
    assert!(chrome.requires.contains(&"pi.things".to_owned()));

    let no_open = ledger
        .cli_flags
        .iter()
        .find(|f| f.flag == "--no-open")
        .expect("--no-open flag in ledger");
    assert_eq!(no_open.origin, FlagOrigin::UltronExtension);

    let upstream_flag_count = ledger
        .cli_flags
        .iter()
        .filter(|f| f.origin == FlagOrigin::Upstream)
        .count();
    assert_eq!(upstream_flag_count, 21);

    for required in ["migrate", "restore", "config check", "plugin install"] {
        assert!(
            ledger.cli_commands.iter().any(|c| c.command == required),
            "missing required CLI command {required}"
        );
    }
}

#[test]
fn parity_ledger_rejects_duplicates_and_undeclared_cycles() {
    let mut broken_dup = ParityLedger::from_file(ledger_path()).expect("load ledger");
    broken_dup.plugins[1].name = broken_dup.plugins[0].name.clone();
    assert!(
        matches!(broken_dup.validate(), Err(LedgerError::Validation(_))),
        "duplicate plugin name must fail validation"
    );

    let mut broken_cycle = ParityLedger::from_file(ledger_path()).expect("load ledger");
    broken_cycle.co_located_cycle_pairs.clear();
    let err = broken_cycle
        .validate()
        .expect_err("undeclared pi.chrome <-> pi.things cycle must fail validation");
    let msg = err.to_string();
    assert!(
        msg.contains("unexpected requires cycle"),
        "expected cycle error, got: {msg}"
    );
}

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn pick<'a, T>(&mut self, slice: &'a [T]) -> &'a T {
        let idx = (self.next_u64() as usize) % slice.len();
        &slice[idx]
    }

    fn hex_token(&mut self, len: usize) -> String {
        const HEX: &[u8] = b"0123456789abcdef";
        let mut out = String::with_capacity(len);
        for _ in 0..len {
            let b = HEX[(self.next_u64() as usize) % HEX.len()];
            out.push(char::from(b));
        }
        out
    }
}

fn synth_payload(rng: &mut XorShift64, depth: usize, temp_root: &str, secrets: &mut Vec<String>) -> Value {
    let unicode_pool = [
        "hello",
        "日本語テスト",
        "🚀🔥✨",
        "e\u{0301}clair",
        "مرحبا",
        "normal-ascii-42",
    ];
    if depth == 0 {
        let tok = format!("sec_{}", rng.hex_token(16));
        match rng.next_u64() % 6 {
            0 => {
                secrets.push(tok.clone());
                Value::String(format!("Bearer {tok}"))
            }
            1 => {
                secrets.push(tok.clone());
                let port = 10000 + (rng.next_u64() % 50000);
                Value::String(format!("http://127.0.0.1:{port}/?token={tok}#token={tok}"))
            }
            2 => Value::String(format!(
                "{} {temp_root}/fuzz-{}/run 2026-12-29T01:25:13Z",
                rng.pick(&unicode_pool),
                rng.hex_token(8)
            )),
            3 => Value::String(format!(
                "{}-{}-{}-{}-{}",
                rng.hex_token(8),
                rng.hex_token(4),
                rng.hex_token(4),
                rng.hex_token(4),
                rng.hex_token(12)
            )),
            4 => Value::Null,
            _ => Value::String((*rng.pick(&unicode_pool)).to_owned()),
        }
    } else if rng.next_u64().is_multiple_of(2) {
        let len = 1 + (rng.next_u64() as usize % 3);
        let items = (0..len)
            .map(|_| synth_payload(rng, depth - 1, temp_root, secrets))
            .collect();
        Value::Array(items)
    } else {
        let mut map = Map::new();
        let vault_secret = format!("vault_{}", rng.hex_token(16));
        secrets.push(vault_secret.clone());
        map.insert("vault_key".to_owned(), Value::String(vault_secret));
        map.insert("nested".to_owned(), synth_payload(rng, depth - 1, temp_root, secrets));
        map.insert("label".to_owned(), Value::String((*rng.pick(&unicode_pool)).to_owned()));
        if rng.next_u64().is_multiple_of(2) {
            map.insert("optional_slot".to_owned(), Value::Null);
        }
        Value::Object(map)
    }
}

#[test]
fn roam_oracle_property_fuzz_12500_ops_50_seeds() {
    let rules = RedactionRule::default_suite();
    let temp_root = ["/", "tmp", "/roam-fuzz"].concat();
    let roles = [
        ActorRole::Owner,
        ActorRole::Member,
        ActorRole::Guest,
        ActorRole::Agent,
        ActorRole::Anonymous,
    ];
    let denials: [Option<&str>; 4] = [None, Some("FORBIDDEN"), Some("UNAUTHORIZED"), Some("RATE_LIMITED")];
    let statuses: [Option<u16>; 4] = [Some(200), Some(201), Some(401), Some(403)];
    let close_codes: [Option<u16>; 4] = [None, Some(1000), Some(4401), Some(4403)];

    let mut total_ops = 0usize;
    for seed in 1_u64..=50 {
        let mut rng = XorShift64(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        for _ in 0..250 {
            total_ops += 1;
            let mut secrets = Vec::new();
            let role = rng.pick(&roles).clone();
            let http_status = *rng.pick(&statuses);
            let ws_close = *rng.pick(&close_codes);
            let denial = *rng.pick(&denials);
            let payload = synth_payload(&mut rng, 2, &temp_root, &mut secrets);

            let trace = vec![event("fuzz.op", Some(role), http_status, ws_close, denial, payload)];
            let once = normalize_trace(&trace, &rules);
            let twice = normalize_trace(&once, &rules);

            assert_eq!(once, twice, "seed={seed} op={total_ops}: Idempotent property violated");

            let wire = serde_json::to_string(&once).expect("serialize normalized trace");
            for secret in &secrets {
                assert!(
                    !wire.contains(secret),
                    "seed={seed} op={total_ops}: NoSecretLeak violated for `{secret}` in {wire}"
                );
            }

            let mut mutated = trace.clone();
            mutated[0].denial_code = match trace[0].denial_code.as_deref() {
                None => Some("FORBIDDEN".to_owned()),
                Some(_) => None,
            };
            assert!(
                !compare_traces(&trace, &mutated, &rules).is_match(),
                "seed={seed} op={total_ops}: DenialPreserved violated"
            );

            if let Value::Object(mut obj) = trace[0].payload.clone() {
                if obj.contains_key("optional_slot") {
                    obj.remove("optional_slot");
                } else {
                    obj.insert("optional_slot".to_owned(), Value::Null);
                }
                let mut null_mut = trace.clone();
                null_mut[0].payload = Value::Object(obj);
                assert!(
                    !compare_traces(&trace, &null_mut, &rules).is_match(),
                    "seed={seed} op={total_ops}: NullVsMissing violated"
                );
            }
        }
    }
    assert_eq!(total_ops, 12_500);
}
