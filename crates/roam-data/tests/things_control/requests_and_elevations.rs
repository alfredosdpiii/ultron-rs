use super::fixtures::{
    approval_type_def, custom_expiry_type_def, elevation_ask, make_origin, question_args,
    setup_req_world as setup_world,
};
use super::{maker_source, person, put_role, put_ws, register_standard_kinds, thing, ws};
use roam_core::ports::access::Role;
use roam_core::world::{Caller, Party, WorldError};
use roam_data::sqlite::SqliteOpenOptions;
use roam_data::things::requests::{
    ASK_ELEVATION_TYPE, ASK_ROLE_TYPE, CloseWhy, RaiseRequestArgs, RaiseSessionArgs, RequestError, RequestOutcome,
    RequestResponse, RequestRule, RequestStatus, RequestStore, RequestTally, RuleDecision, THING_REQUEST_TYPE,
    resolve_request,
};
use roam_data::things::{PutThingArgs, SetRoleArgs, ThingsWorld};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::{Arc, Barrier};
use std::thread;

pub fn request_rules_and_form_schema_parity() {
    let p1 = person("person:r1");
    let p2 = person("person:r2");
    let p3 = person("person:r3");

    let no_answer = RequestTally {
        addressees: vec![p1.clone(), p2.clone()],
        removed: 0,
        responses: vec![RequestResponse::Answer {
            person: p1.clone(),
            answer: json!({ "choice": "No" }),
        }],
        expired: false,
    };
    assert_eq!(
        resolve_request(&RequestRule::First, &no_answer),
        Some(RuleDecision::Resolved {
            result: json!({ "choice": "No" }),
        }),
        "first rule distinguishes a No answer from declining"
    );

    let declined = RequestTally {
        addressees: vec![p1.clone(), p2.clone()],
        removed: 0,
        responses: vec![RequestResponse::Decline {
            person: p1.clone(),
            why: Some("busy".to_owned()),
        }],
        expired: false,
    };
    assert_eq!(
        resolve_request(&RequestRule::First, &declined),
        Some(RuleDecision::Declined {
            by: p1.clone(),
            why: Some("busy".to_owned()),
        }),
        "first rule declines on Decline"
    );

    let one_ans_one_dec = RequestTally {
        addressees: vec![p1.clone(), p2.clone()],
        removed: 0,
        responses: vec![
            RequestResponse::Answer {
                person: p1.clone(),
                answer: json!({ "choice": "Yes" }),
            },
            RequestResponse::Decline {
                person: p2.clone(),
                why: None,
            },
        ],
        expired: false,
    };
    assert_eq!(
        resolve_request(&RequestRule::Quorum { needs: 2 }, &one_ans_one_dec),
        None,
        "quorum counts only answers and ignores declines"
    );
    assert_eq!(
        resolve_request(&RequestRule::Everyone, &one_ans_one_dec),
        Some(RuleDecision::Resolved {
            result: json!({ "answered": 1 }),
        }),
        "everyone counts declines as responses"
    );

    let open_majority = RequestTally {
        addressees: vec![p1.clone(), p2.clone(), p3],
        removed: 0,
        responses: vec![
            RequestResponse::Answer {
                person: p1.clone(),
                answer: json!({ "choice": "No" }),
            },
            RequestResponse::Decline {
                person: p2.clone(),
                why: None,
            },
        ],
        expired: false,
    };
    assert_eq!(
        resolve_request(
            &RequestRule::Majority {
                field: "choice".to_owned(),
            },
            &open_majority,
        ),
        None,
        "majority stays open while 3rd addressee can still swing vote"
    );

    let removed_keeps_threshold = RequestTally {
        addressees: vec![p1.clone(), p2.clone()],
        removed: 1,
        responses: vec![RequestResponse::Answer {
            person: p1.clone(),
            answer: json!({ "choice": "Yes" }),
        }],
        expired: false,
    };
    assert_eq!(
        resolve_request(
            &RequestRule::Majority {
                field: "choice".to_owned(),
            },
            &removed_keeps_threshold,
        ),
        None,
        "removing an original recipient preserves the original majority threshold"
    );
    let impossible_after_removal = RequestTally {
        addressees: vec![p1.clone(), p2.clone()],
        removed: 1,
        responses: vec![
            RequestResponse::Answer {
                person: p1,
                answer: json!({ "choice": "Yes" }),
            },
            RequestResponse::Answer {
                person: p2,
                answer: json!({ "choice": "No" }),
            },
        ],
        expired: false,
    };
    assert_eq!(
        resolve_request(
            &RequestRule::Majority {
                field: "choice".to_owned(),
            },
            &impossible_after_removal,
        ),
        Some(RuleDecision::Resolved {
            result: json!({ "value": Value::Null }),
        }),
        "majority resolves null once no choice can reach threshold"
    );

    let f = setup_world();
    let mut store = RequestStore::new(&f.world);

    let role_err = store.raise(RaiseRequestArgs {
        request_type: ASK_ROLE_TYPE.to_owned(),
        ..question_args(
            &f.release,
            Party::Person {
                person: f.owner.clone(),
            },
            1_000,
        )
    });
    assert!(
        matches!(role_err, Err(RequestError::InvalidArgs(_))),
        "retired AskRole must refuse"
    );

    let custom_def = approval_type_def();
    store.register_type(custom_def.clone()).expect("register v1");

    let mut drifted = custom_def;
    drifted.input_schema.additional_properties = true;
    assert!(
        matches!(
            store.register_type(drifted),
            Err(RequestError::FormSchemaMismatch { .. })
        ),
        "mutating form schema at same version must fail fingerprint drift"
    );

    for bad_input in [json!({}), json!({ "note": "x", "extra": 1 })] {
        assert!(
            matches!(
                store.raise(RaiseRequestArgs {
                    request_type: "test.approval".to_owned(),
                    input: bad_input,
                    ..question_args(
                        &f.release,
                        Party::Person {
                            person: f.owner.clone()
                        },
                        1_000
                    )
                }),
                Err(RequestError::InvalidArgs(_))
            ),
            "invalid form schema payload must be rejected before write"
        );
    }

    for bad_lifetime in [10_001, 0, -5] {
        assert!(
            matches!(
                store.raise(RaiseRequestArgs {
                    request_type: "test.approval".to_owned(),
                    input: json!({ "note": "ok" }),
                    lifetime_ms: Some(bad_lifetime),
                    ..question_args(
                        &f.release,
                        Party::Person {
                            person: f.owner.clone()
                        },
                        1_000
                    )
                }),
                Err(RequestError::InvalidArgs(_))
            ),
            "lifetime outside (0, type.lifetime_ms] must refuse"
        );
    }
}

pub fn request_lifecycle_answers_deadlines_and_races() {
    let f = setup_world();
    let mut store = RequestStore::new(&f.world);

    for bad in [person("person:absent"), f.viewer.clone()] {
        let mut args = question_args(
            &f.release,
            Party::Person {
                person: f.owner.clone(),
            },
            1_000,
        );
        args.to = Some(vec![f.ada.clone(), bad]);
        assert!(
            matches!(store.raise(args), Err(RequestError::InvalidArgs(_))),
            "absent or ineligible explicit recipient must produce InvalidArgs"
        );
    }

    assert!(
        matches!(
            store.raise(question_args(
                &f.release,
                Party::Person {
                    person: person("person:removed"),
                },
                1_000,
            )),
            Err(RequestError::InvalidArgs(_))
        ),
        "removed person as asker must refuse"
    );

    let (q_ordinary, _) = store
        .raise(question_args(
            &f.release,
            Party::Agent {
                session: f.session.clone(),
            },
            1_000,
        ))
        .expect("raise in release");
    let v_ord = store.read_request(&q_ordinary).expect("read").expect("exists");
    assert!(
        !v_ord.addressees.contains(&f.owner) && v_ord.addressees.contains(&f.ada),
        "owner stays fallback when ordinary recipients exist"
    );
    let (q_fallback, _) = store
        .raise(question_args(
            &f.ops,
            Party::Agent {
                session: f.session.clone(),
            },
            1_000,
        ))
        .expect("raise in ops");
    let v_fb = store.read_request(&q_fallback).expect("read").expect("exists");
    assert_eq!(
        v_fb.addressees,
        vec![f.owner.clone()],
        "owner acts as fallback when workspace has no ordinary recipients"
    );

    let mut q_args = question_args(
        &f.release,
        Party::Person {
            person: f.owner.clone(),
        },
        2_000,
    );
    q_args.rule = Some(RequestRule::Quorum { needs: 2 });
    let (req_quorum, status) = store.raise(q_args).expect("raise quorum");
    assert_eq!(status, RequestStatus::Open);

    let mut bad_q = question_args(
        &f.release,
        Party::Person {
            person: f.owner.clone(),
        },
        2_000,
    );
    bad_q.rule = Some(RequestRule::Quorum { needs: 99 });
    assert!(
        matches!(store.raise(bad_q), Err(RequestError::InvalidArgs(_))),
        "quorum exceeding electorate must refuse"
    );

    assert!(
        matches!(
            store.answer(&req_quorum, &f.ada, json!({ "text": "InvalidChoice" }), 2_100),
            Err(RequestError::InvalidArgs(_))
        ),
        "unoffered question choice must fail validation"
    );
    assert!(
        store
            .answer(&req_quorum, &f.ada, json!({ "text": "Later" }), 2_200)
            .expect("ada first answer")
            .is_none(),
        "quorum(2) stays open after first answer"
    );
    assert!(
        store
            .answer(&req_quorum, &f.ada, json!({ "text": "Yes" }), 2_300)
            .expect("ada replacement answer")
            .is_none(),
        "replacing own answer while open keeps quorum open"
    );
    assert!(
        store
            .decline(&req_quorum, &f.bo, Some("wait".to_owned()), 2_400)
            .expect("bo decline")
            .is_none(),
        "decline does not count toward quorum"
    );
    let settled = store
        .answer(&req_quorum, &f.bo, json!({ "text": "Yes" }), 2_500)
        .expect("bo answer")
        .expect("quorum settled");
    match settled {
        RequestOutcome::Resolved { result, answers, .. } => {
            assert_eq!(result, json!({ "answered": 2 }));
            assert_eq!(answers.len(), 2);
            let ada_ans = answers.iter().find(|a| a.person == f.ada).expect("ada record");
            assert_eq!(ada_ans.answer, json!({ "text": "Yes" }), "latest replaced answer wins");
        }
        other => panic!("expected resolved quorum, got {other:?}"),
    }
    assert!(
        matches!(
            store.answer(&req_quorum, &f.cy, json!({ "text": "No" }), 2_600),
            Err(RequestError::AlreadySettled)
        ),
        "late response after settlement must fail AlreadySettled"
    );

    let (req_w, _) = store
        .raise(question_args(
            &f.release,
            Party::Person {
                person: f.owner.clone(),
            },
            3_000,
        ))
        .expect("raise withdrawable");
    let withdrawn = store.withdraw(&req_w, &f.owner, 3_100).expect("withdraw");
    assert!(matches!(
        withdrawn,
        RequestOutcome::Closed {
            why: CloseWhy::Withdrawn,
            ..
        }
    ));
    assert_eq!(
        store.withdraw(&req_w, &f.owner, 3_200).expect("idempotent withdraw"),
        withdrawn,
        "repeat withdraw returns the original settled outcome"
    );

    store
        .register_type(custom_expiry_type_def())
        .expect("register custom exp");
    let (req_ce, _) = store
        .raise(RaiseRequestArgs {
            request_type: "test.custom_exp".to_owned(),
            input: json!({}),
            lifetime_ms: Some(1_000),
            ..question_args(
                &f.release,
                Party::Person {
                    person: f.owner.clone(),
                },
                10_000,
            )
        })
        .expect("raise custom exp");
    assert!(
        store
            .answer(&req_ce, &f.ada, json!({ "v": 1 }), 10_200)
            .expect("ada vote")
            .is_none()
    );
    assert!(
        matches!(
            store.answer(&req_ce, &f.bo, json!({ "v": 2 }), 11_000),
            Err(RequestError::Expired)
        ),
        "answer at deadline must fail Expired"
    );
    let expired_outcomes = store.expire_due(11_000).expect("expire due");
    let ce_out = expired_outcomes
        .into_iter()
        .find(|o| matches!(o, RequestOutcome::Resolved { request, .. } if request == &req_ce))
        .expect("custom rule produced final decision at expiry");
    assert!(matches!(
        ce_out,
        RequestOutcome::Resolved { result, .. } if result == json!({ "final_votes": 1 })
    ));

    let (req_dep, _) = store
        .raise(question_args(
            &f.release,
            Party::Person { person: f.ada.clone() },
            20_000,
        ))
        .expect("raise departing");
    let mut dep_ws = BTreeSet::new();
    dep_ws.insert(f.release.clone());
    store
        .departing(&dep_ws, std::slice::from_ref(&f.ada), 20_100)
        .expect("departing");
    let dep_view = store.read_request(&req_dep).expect("read").expect("exists");
    assert!(
        matches!(
            dep_view.outcome,
            Some(RequestOutcome::Closed {
                why: CloseWhy::AskerGone,
                ..
            })
        ),
        "asker leaving takes precedence over place loss"
    );

    let make_rec = store
        .raise_session(RaiseSessionArgs {
            session: f.session.clone(),
            workspace: Some(f.release.clone()),
            request_type: THING_REQUEST_TYPE.to_owned(),
            input: json!({ "kind": "test.tool", "category": "kind" }),
            why: "Need a tool".to_owned(),
            invocation: "inv-make-1".to_owned(),
            origin: make_origin("conv-1", "tc-1"),
            to: None,
            lifetime_ms: None,
            now_ms: 30_000,
        })
        .expect("raise thing request");
    let created_id = thing("thing-made-1");
    let made_out = store
        .complete_thing(
            &make_rec.request,
            &f.ada,
            PutThingArgs {
                thing: created_id.clone(),
                workspace: f.release.clone(),
                kind: "test.tool".to_owned(),
                name: "Created Tool".to_owned(),
                fixed: false,
                origin: None,
                seeded: false,
            },
            30_100,
        )
        .expect("complete thing");
    assert!(matches!(made_out, RequestOutcome::Resolved { .. }));
    assert!(
        f.world.thing_answer(&Caller::Server, &f.release, &created_id).is_some(),
        "complete_thing commits thing and settlement atomically"
    );

    run_concurrent_settlement_race();
}

fn run_concurrent_settlement_race() {
    let tmp = super::make_temp_dir();
    let db_path = tmp.path().join("race.sqlite");
    let w1 = ThingsWorld::open(&db_path, SqliteOpenOptions::normal()).expect("open w1");
    register_standard_kinds(&w1);
    let r_owner = person("person:ro");
    let r_a = person("person:ra");
    let r_b = person("person:rb");
    w1.put_person(r_owner.clone(), "RO", true).expect("ro");
    w1.put_person(r_a.clone(), "RA", false).expect("ra");
    w1.put_person(r_b.clone(), "RB", false).expect("rb");
    let r_root = ws("ws-r-root");
    put_ws(&w1, &r_root, None, "Root");
    put_role(
        &w1,
        r_root.as_str(),
        Party::Person { person: r_a.clone() },
        Role::Editor,
    );
    put_role(
        &w1,
        r_root.as_str(),
        Party::Person { person: r_b.clone() },
        Role::Editor,
    );
    let s1 = RequestStore::new(&w1);
    let (race_req, _) = s1
        .raise(question_args(&r_root, Party::Person { person: r_owner }, 40_000))
        .expect("raise race req");

    let shared_world = Arc::new(w1);
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = [(r_a, "Yes"), (r_b, "No")]
        .into_iter()
        .map(|(p, choice)| {
            let w = Arc::clone(&shared_world);
            let b = Arc::clone(&barrier);
            let req = race_req.clone();
            thread::spawn(move || {
                let st = RequestStore::new(&w);
                b.wait();
                st.answer(&req, &p, json!({ "text": choice }), 40_100)
            })
        })
        .collect();
    let mut winners = 0usize;
    let mut losers = 0usize;
    for h in handles {
        match h.join().expect("thread join") {
            Ok(Some(RequestOutcome::Resolved { .. })) => winners += 1,
            Err(RequestError::AlreadySettled) => losers += 1,
            other => panic!("unexpected race outcome: {other:?}"),
        }
    }
    assert_eq!((winners, losers), (1, 1), "exactly one racing answer must settle");
}

pub fn elevation_paths_atomic_close_outside_and_renewals() {
    let f = setup_world();
    put_role(
        &f.world,
        f.projects.as_str(),
        Party::Person { person: f.ada.clone() },
        Role::Admin,
    );
    put_role(
        &f.world,
        f.release.as_str(),
        Party::Person { person: f.bo.clone() },
        Role::Admin,
    );
    let store = RequestStore::new(&f.world);

    assert!(
        matches!(
            store.raise(RaiseRequestArgs {
                request_type: ASK_ELEVATION_TYPE.to_owned(),
                input: json!({}),
                ..question_args(&f.projects, Party::Person { person: f.ada.clone() }, 1_000)
            }),
            Err(RequestError::Forbidden(_))
        ),
        "only agents may raise elevation requests"
    );
    assert!(
        matches!(
            store.raise_session(elevation_ask(&f.session, &f.projects, "", "e-empty", "c1", "t1", 1_000)),
            Err(RequestError::InvalidArgs(_))
        ),
        "empty elevation reason must refuse"
    );
    let mut bad_to = elevation_ask(&f.session, &f.projects, "need admin", "e-to", "c1", "t2", 1_000);
    bad_to.to = Some(vec![f.ada.clone()]);
    assert!(
        matches!(store.raise_session(bad_to), Err(RequestError::InvalidArgs(_))),
        "explicit recipients on elevation ask must refuse"
    );
    assert!(
        matches!(
            store.raise_session(elevation_ask(
                &f.session, &f.ops, "want ops", "e-ops", "c1", "t3", 1_000
            )),
            Err(RequestError::InvalidArgs(_))
        ),
        "off-path sibling workspace must fail elevationAskPath"
    );

    let ask1 = store
        .raise_session(elevation_ask(
            &f.session,
            &f.projects,
            "Deploy release",
            "inv-elev-1",
            "c1",
            "t4",
            1_000,
        ))
        .expect("raise elevation on projects");
    assert_eq!(ask1.status, RequestStatus::Open);

    let joined = store
        .raise_session(elevation_ask(
            &f.session,
            &f.projects,
            "Deploy release",
            "inv-elev-2",
            "c2",
            "t5",
            1_200,
        ))
        .expect("join open elevation");
    assert_eq!(
        joined.request, ask1.request,
        "pending elevation asks deduplicate on session+workspace"
    );

    for bad_answer in [
        json!({ "workspace": f.root.as_str(), "until": 50_000 }),
        json!({ "workspace": f.ops.as_str(), "until": 50_000 }),
        json!({ "workspace": f.projects.as_str(), "until": 1_500 }),
    ] {
        assert!(
            store.answer(&ask1.request, &f.ada, bad_answer, 2_000).is_err(),
            "wider path, off-path, or past until must fail elevationGrantPath"
        );
    }

    assert_eq!(
        f.world
            .role_at(
                &Caller::Person {
                    person: f.viewer.clone()
                },
                &f.session
            )
            .role,
        Role::Viewer,
        "outside viewer initially sees open session"
    );

    let approved = store
        .answer(
            &ask1.request,
            &f.ada,
            json!({ "workspace": f.release.as_str(), "until": 100_000 }),
            2_000,
        )
        .expect("ada approves narrower elevation")
        .expect("elevation resolved");
    assert!(matches!(approved, RequestOutcome::Resolved { .. }));

    assert_eq!(
        f.world
            .role_at(
                &Caller::Person {
                    person: f.viewer.clone()
                },
                &f.session
            )
            .role,
        Role::None,
        "close_outside flips session Private atomically, closing outside viewers"
    );
    assert_eq!(
        f.world
            .role_at(
                &Caller::Agent {
                    session: f.session.clone()
                },
                &f.release
            )
            .role,
        Role::Admin,
        "approved elevation grants Admin to session agents at chosen workspace"
    );
    let unpriv = f.world.set_private(&f.session, false);
    assert!(
        matches!(unpriv, Err(WorldError::OpenRefusal { .. })),
        "open_refusal blocks un-privatizing while outside elevation is live"
    );

    let retry = store
        .raise_session(elevation_ask(
            &f.session,
            &f.projects,
            "Deploy release",
            "inv-elev-1",
            "c1",
            "t4",
            3_000,
        ))
        .expect("idempotent invocation retry");
    assert_eq!(retry.request, ask1.request);
    assert_eq!(retry.status, RequestStatus::Resolved);

    put_role(
        &f.world,
        f.session.as_str(),
        Party::Person { person: f.bo.clone() },
        Role::Viewer,
    );
    put_role(
        &f.world,
        f.session.as_str(),
        Party::Person {
            person: f.viewer.clone(),
        },
        Role::Viewer,
    );
    let bo_rows = store.session_elevations(&f.session, &Caller::Person { person: f.bo.clone() });
    assert_eq!(bo_rows.len(), 1);
    assert_eq!(bo_rows[0].place, "Release");
    assert!(bo_rows[0].take_back, "Admin at Release gets take_back");

    let viewer_rows = store.session_elevations(
        &f.session,
        &Caller::Person {
            person: f.viewer.clone(),
        },
    );
    assert_eq!(viewer_rows.len(), 1);
    assert_eq!(viewer_rows[0].place, "Release");
    assert!(!viewer_rows[0].take_back, "Viewer at Release cannot take_back");

    let guest = person("person:guest");
    f.world.put_person(guest.clone(), "Guest", false).expect("put guest");
    f.world
        .set_role(SetRoleArgs {
            at: f.session.as_str().to_owned(),
            party: Party::Person { person: guest.clone() },
            role: Role::Viewer,
            extras: Vec::new(),
            source: maker_source(),
        })
        .expect("guest in session");
    let guest_rows = store.session_elevations(&f.session, &Caller::Person { person: guest });
    assert_eq!(guest_rows.len(), 1);
    assert_eq!(
        guest_rows[0].place, "",
        "place name masked when absent at elevated place"
    );
    assert!(!guest_rows[0].take_back);

    let ask2 = store
        .raise_session(elevation_ask(
            &f.session,
            &f.projects,
            "Renew deploy",
            "inv-elev-3",
            "c3",
            "t6",
            4_000,
        ))
        .expect("second elevation ask");
    let ask2_view = store.read_request(&ask2.request).expect("read").expect("exists");
    assert_eq!(
        ask2_view.input,
        json!({ "renewal": { "lasted_ms": 98_000, "workspace": f.release.as_str() } }),
        "subsequent elevation ask carries prior approval renewal metadata"
    );
    let dec2 = store
        .decline(&ask2.request, &f.ada, Some("not now".to_owned()), 4_100)
        .expect("decline ask2")
        .expect("declined");
    assert!(matches!(dec2, RequestOutcome::Declined { .. }));

    f.world.archive_workspace(&f.projects).expect("archive projects");
    let archived_ask = store.raise_session(elevation_ask(
        &f.session,
        &f.session,
        "Under archived ancestor",
        "inv-elev-arch",
        "c4",
        "t7",
        5_000,
    ));
    assert!(
        matches!(archived_ask, Err(RequestError::InvalidArgs(_))),
        "archived ancestor above session must fail elevationAskPath"
    );
}
