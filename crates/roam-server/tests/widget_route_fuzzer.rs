use roam_server::widget_route::{
    ERROR_MAX, IssueLoadTokenInput, OpenFrameInput, SetPresenceInput, StateDeltaOp, WidgetErrorKind, WidgetErrorReport,
    WidgetRouteService,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407))
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        self.0
    }

    fn range(&mut self, max: usize) -> usize {
        usize::try_from(self.next() % (max as u64)).unwrap_or(0)
    }
}

fn assert_dual_sandbox_headers(headers: &[(String, String)], has_framer: bool) {
    let csp = headers
        .iter()
        .find(|(k, _)| k == "Content-Security-Policy")
        .map(|(_, v)| v.as_str())
        .expect("CSP header must be present");
    assert!(csp.contains("sandbox allow-scripts allow-modals"));
    assert!(csp.contains("frame-ancestors 'self'"));
    assert!(!csp.contains("allow-same-origin"));
    assert!(headers.iter().any(|(k, v)| k == "Cache-Control" && v == "no-store"));
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "X-Content-Type-Options" && v == "nosniff")
    );
    if !has_framer {
        assert!(headers.iter().any(|(k, v)| k == "X-Frame-Options" && v == "SAMEORIGIN"));
    }
}

fn run_consume_step(
    svc: &WidgetRouteService,
    widget_id: &str,
    issued_tokens: &[(String, u64, &str, bool)],
    consumed_tokens: &mut BTreeSet<String>,
    read_model: &BTreeSet<&str>,
    now_ms: u64,
    idx: usize,
) {
    let (token, ver, owner_p, has_framer) = &issued_tokens[idx];
    let already_used = consumed_tokens.contains(token);
    let res = svc.consume_load_token_and_serve(widget_id, *ver, token, now_ms);
    if already_used || !read_model.contains(owner_p) {
        assert_eq!(
            res.expect_err("replayed or revoked token must fail with 403")
                .status_code(),
            403
        );
        return;
    }
    let Ok(doc) = res else {
        return;
    };
    assert!(consumed_tokens.insert(token.clone()));
    assert_dual_sandbox_headers(&doc.headers, *has_framer);
    assert_eq!(
        svc.consume_load_token_and_serve(widget_id, *ver, token, now_ms)
            .expect_err("immediate replay must 403")
            .status_code(),
        403
    );
}

#[test]
fn widget_route_stateful_fuzzer_64_seeds_19200_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 300;
    const PRINCIPALS: [&str; 4] = ["owner", "alice", "bob", "mallory"];
    let mut total_ops: usize = 0;

    for seed in 1..=SEEDS {
        let mut rng = Lcg::new(seed);
        let svc = WidgetRouteService::new();
        let widget_id = format!("fuzz-w-{seed}");
        let v1 = svc
            .create_or_update_widget(
                &widget_id,
                "Fuzz",
                "<!doctype html><html><body>v1</body></html>",
                "owner",
                1_000,
            )
            .expect("create initial widget");

        let mut known_versions: BTreeMap<u64, String> = BTreeMap::new();
        known_versions.insert(v1.version, v1.sha256);

        let mut read_model: BTreeSet<&str> = BTreeSet::new();
        read_model.insert("owner");

        let mut issued_tokens: Vec<(String, u64, &str, bool)> = Vec::new();
        let mut consumed_tokens: BTreeSet<String> = BTreeSet::new();
        let mut now_ms: u64 = 1_000;
        let mut frame_seq: u64 = 0;

        for step in 0..OPS_PER_SEED {
            total_ops += 1;
            now_ms += 25;
            let op = rng.range(9);
            let principal = PRINCIPALS[rng.range(PRINCIPALS.len())];

            match op {
                0 => {
                    let html = format!("<!doctype html><html><body>seed-{seed}-step-{step}</body></html>");
                    let rec = svc
                        .create_or_update_widget(&widget_id, "Fuzz", &html, "owner", now_ms)
                        .expect("write version");
                    assert_eq!(rec.version as usize, known_versions.len() + 1);
                    known_versions.insert(rec.version, rec.sha256);
                }
                1 => {
                    if principal == "owner" {
                        continue;
                    }
                    let allow = rng.range(2) == 0;
                    let _ = svc.set_read_access(&widget_id, principal, allow).expect("set read");
                    if allow {
                        read_model.insert(principal);
                    } else {
                        read_model.remove(principal);
                        let frames = svc.list_frames(&widget_id, "owner").expect("list frames");
                        assert!(frames.iter().all(|f| f.principal != principal));
                        let presence = svc.list_presence(&widget_id, "owner", now_ms).expect("list presence");
                        assert!(presence.iter().all(|p| p.principal != principal));
                    }
                }
                2 => {
                    let ver = (rng.range(known_versions.len()) + 1) as u64;
                    let framer = (rng.range(2) == 0).then_some("https://radius.example");
                    let res = svc.issue_load_token(IssueLoadTokenInput {
                        widget_id: &widget_id,
                        version: Some(ver),
                        principal,
                        framer_origin: framer,
                        now_ms,
                        ttl_ms: Some(5_000),
                    });
                    if read_model.contains(principal) {
                        let tok = res.expect("authorized principal must get token");
                        issued_tokens.push((tok.token, ver, principal, framer.is_some()));
                    } else {
                        assert_eq!(res.expect_err("unauthorized must 403").status_code(), 403);
                    }
                }
                3 => {
                    if !issued_tokens.is_empty() {
                        let idx = rng.range(issued_tokens.len());
                        run_consume_step(
                            &svc,
                            &widget_id,
                            &issued_tokens,
                            &mut consumed_tokens,
                            &read_model,
                            now_ms,
                            idx,
                        );
                    }
                }
                4 => {
                    frame_seq += 1;
                    let frame_id = format!("f-{frame_seq}");
                    let ver = (rng.range(known_versions.len()) + 1) as u64;
                    let res = svc.open_frame(OpenFrameInput {
                        widget_id: &widget_id,
                        version: ver,
                        frame_id: &frame_id,
                        principal,
                        name: principal,
                        width: 640,
                        height: 480,
                        visible: true,
                        now_ms,
                    });
                    if read_model.contains(principal) {
                        res.expect("authorized open frame");
                    } else {
                        assert_eq!(res.expect_err("unauthorized open frame").status_code(), 403);
                    }
                }
                5 => {
                    let ops = vec![
                        StateDeltaOp::Set {
                            key: format!("k{}", rng.range(8)),
                            value: json!(step),
                        },
                        StateDeltaOp::Increment {
                            key: "counter".to_owned(),
                            delta: 1.0,
                        },
                    ];
                    let res = svc.apply_state_ops(&widget_id, principal, &ops);
                    if read_model.contains(principal) {
                        let st = res.expect("authorized state delta");
                        assert!(st.revision >= 1);
                    } else {
                        assert_eq!(res.expect_err("unauthorized state delta").status_code(), 403);
                    }
                }
                6 => {
                    let frame_id = format!("pf-{}", rng.range(4));
                    let res = svc.set_presence(SetPresenceInput {
                        widget_id: &widget_id,
                        frame_id: &frame_id,
                        principal,
                        name: principal,
                        visible: true,
                        value_json: &format!(r#"{{"step":{step}}}"#),
                        now_ms,
                    });
                    if read_model.contains(principal) {
                        res.expect("authorized presence");
                    } else {
                        assert_eq!(res.expect_err("unauthorized presence").status_code(), 403);
                    }
                }
                7 => {
                    let fake_token = format!("SECRET_TOK_{seed}_{step}");
                    let latest = known_versions.len() as u64;
                    let reports = vec![WidgetErrorReport {
                        kind: WidgetErrorKind::Uncaught,
                        text: format!(
                            "Err at http://127.0.0.1:8799/_ultron-roam/widgets/frame/{widget_id}/{latest}/{fake_token}:1:1"
                        ),
                    }];
                    let res = svc.record_errors(&widget_id, latest, principal, &reports, now_ms);
                    if read_model.contains(principal) {
                        let errs = res.expect("record errors");
                        assert!(
                            errs.iter()
                                .all(|e| !e.text.contains("SECRET_TOK_") && e.text.chars().count() <= ERROR_MAX)
                        );
                    } else {
                        assert_eq!(res.expect_err("unauthorized error report").status_code(), 403);
                    }
                }
                _ => {
                    let ver = (rng.range(known_versions.len()) + 1) as u64;
                    let rec = svc.get_version(&widget_id, ver, "owner").expect("read version");
                    assert_eq!(rec.sha256, known_versions[&ver], "version hash mutated");
                }
            }
        }
    }

    assert!(total_ops >= 16_000, "fuzzer must run >= 16,000 ops, ran {total_ops}");
}
