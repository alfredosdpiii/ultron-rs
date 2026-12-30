use roam_data::things::text::{
    AnchorRange, BATCH_TEXT_MAX, ChangeSet, ChangeSpec, CompactSavedIdList, CursorBind, CursorOwner, ElementId, IdList,
    IdListError, IndexBias, KEEP_MEMBERS, Mutation, MutationApplied, RopeText, SavedIdListItem, SqliteTextStore,
    TextClient, TextEditArgs, TextEdited, TextEngineError, TextLog, TextLogError, TextQuote, TextReplacement, TextRow,
    ThingTextOptions, ThingTextOwner, apply_mutation, apply_raw_utf16_insert, apply_row_checked, common_stretch_utf16,
    is_well_formed_utf16, joined, mark_of, state_of,
};
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Deserialize)]
struct MarkCase {
    input: String,
    expected: String,
}

#[derive(Deserialize)]
struct WireCase {
    name: String,
    json: serde_json::Value,
}

#[derive(Deserialize)]
struct MutationParityCase {
    name: String,
    initial: String,
    mutations: Vec<serde_json::Value>,
    expected_applied: Vec<bool>,
    expected_text: String,
}

#[derive(Deserialize)]
struct TextVectorsFile {
    oracle_commit: String,
    mark_of_cases: Vec<MarkCase>,
    mutation_wire_tuples: Vec<WireCase>,
    row_wire_tuples: Vec<WireCase>,
    mutation_parity_cases: Vec<MutationParityCase>,
}

fn load_vectors() -> TextVectorsFile {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join("things_text_d5c6ac06_vectors.json");
    let raw = std::fs::read_to_string(&path).expect("read things_text_d5c6ac06_vectors.json");
    serde_json::from_str(&raw).expect("parse things_text_d5c6ac06_vectors.json")
}

pub fn verify_d5c6ac06_differential_vectors() {
    let vectors = load_vectors();
    assert_eq!(vectors.oracle_commit, "d5c6ac06");

    for mc in &vectors.mark_of_cases {
        assert_eq!(mark_of(&mc.input), mc.expected, "mark_of mismatch for {:?}", mc.input);
    }

    for wc in &vectors.mutation_wire_tuples {
        let parsed: Mutation = serde_json::from_value(wc.json.clone())
            .unwrap_or_else(|e| panic!("mutation wire case {} failed: {e}", wc.name));
        let reencoded = serde_json::to_value(&parsed).expect("serialize mutation");
        assert_eq!(reencoded, wc.json, "mutation wire roundtrip {}", wc.name);
    }
    for rc in &vectors.row_wire_tuples {
        let parsed: TextRow =
            serde_json::from_value(rc.json.clone()).unwrap_or_else(|e| panic!("row wire case {} failed: {e}", rc.name));
        let reencoded = serde_json::to_value(&parsed).expect("serialize row");
        assert_eq!(reencoded, rc.json, "row wire roundtrip {}", rc.name);
    }

    for case in &vectors.mutation_parity_cases {
        let mut state = state_of(&case.initial, "0.0");
        assert_eq!(case.mutations.len(), case.expected_applied.len());
        for (idx, (raw_m, &want)) in case.mutations.iter().zip(case.expected_applied.iter()).enumerate() {
            let m: Mutation = serde_json::from_value(raw_m.clone()).expect("parse mutation");
            match apply_mutation(&state, &m) {
                MutationApplied::Applied { state: next, .. } => {
                    assert!(want, "case {} step {} unexpectedly applied", case.name, idx);
                    state = next;
                }
                MutationApplied::Dropped => {
                    assert!(!want, "case {} step {} unexpectedly dropped", case.name, idx);
                }
            }
        }
        assert_eq!(state.text.as_string(), case.expected_text, "case {}", case.name);
        assert_eq!(state.ids.len(), state.text.utf16_len(), "ids/text len {}", case.name);
    }

    verify_id_list_articulated_parity();
    verify_utf16_lone_surrogates_and_common_stretch();
    verify_anchors_folds_and_obsolescence();
    verify_out_of_order_and_foreign_bunch_rejection();
    verify_client_coalescing_retry_and_forgotten_member();
    verify_server_replace_set_text_and_store_retire();
}

fn verify_id_list_articulated_parity() {
    let empty = IdList::new();
    let empty_compact = empty.save_compact();
    assert_eq!(
        empty_compact,
        CompactSavedIdList {
            bunch_ids: vec![],
            signed_counts: vec![],
            start_counter_deltas: vec![],
            start_counter_values: vec![],
        }
    );
    assert_eq!(IdList::load_compact(&empty_compact).expect("load empty"), empty);

    let ids = empty.insert_after(None, ElementId::new("0.0", 0), 5).expect("insert 5");
    assert_eq!(ids.len(), 5);
    assert_eq!(ids.max_counter("0.0"), Some(4));
    assert_eq!(ids.max_counter("9.9"), None);

    assert_eq!(
        ids.insert_after(None, ElementId::new("0.0", 2), 2),
        Err(IdListError::AlreadyKnown)
    );
    assert_eq!(
        ids.insert_after(Some(&ElementId::new("missing", 0)), ElementId::new("1.0", 0), 1),
        Err(IdListError::UnknownAfter)
    );

    let del1 = ids.delete(&ElementId::new("0.0", 1)).delete(&ElementId::new("0.0", 2));
    assert_eq!(del1.len(), 3);
    assert_eq!(del1.total_len(), 5);
    assert_eq!(del1.run_counts(), (2, 1)); // [0..1 present, 1..3 deleted, 3..5 present]
    assert!(del1.is_known(&ElementId::new("0.0", 1)));
    assert!(!del1.has(&ElementId::new("0.0", 1)));
    assert_eq!(del1.index_of(&ElementId::new("0.0", 1), IndexBias::None), Some(-1));
    assert_eq!(del1.index_of(&ElementId::new("0.0", 1), IndexBias::Left), Some(0));
    assert_eq!(del1.index_of(&ElementId::new("0.0", 1), IndexBias::Right), Some(1));

    let compact = del1.save_compact();
    assert_eq!(compact.bunch_ids, vec!["0.0", "0.0", "0.0"]);
    assert_eq!(compact.signed_counts, vec![1, -2, 2]);
    assert_eq!(compact.start_counter_deltas, vec![1, 1]);
    assert_eq!(compact.start_counter_values, vec![1, 3]);
    let reloaded = IdList::load_compact(&compact).expect("reload compact");
    assert_eq!(reloaded, del1);

    let restored = del1
        .undelete(&ElementId::new("0.0", 1))
        .undelete(&ElementId::new("0.0", 2));
    assert_eq!(restored.len(), 5);
    assert_eq!(restored.run_counts(), (1, 0));
    assert_eq!(
        restored.save(),
        vec![SavedIdListItem {
            bunch_id: "0.0".into(),
            start_counter: 0,
            count: 5,
            is_deleted: false,
        }]
    );

    assert_eq!(del1.cursor_at(0, CursorBind::Left), Some(None));
    assert_eq!(
        del1.cursor_at(1, CursorBind::Left),
        Some(Some(ElementId::new("0.0", 0)))
    );
    assert_eq!(
        del1.cursor_index(Some(&ElementId::new("0.0", 2)), CursorBind::Left),
        Some(1)
    );
    assert_eq!(del1.cursor_at(3, CursorBind::Right), Some(None));

    let mut prepended = IdList::new();
    for i in 0..300u64 {
        prepended = prepended
            .insert_after(None, ElementId::new(format!("p.{i}"), 0), 1)
            .expect("prepend");
    }
    assert_eq!(prepended.len(), 300);
    assert_eq!(prepended.at(0), Some(ElementId::new("p.299", 0)));
    assert_eq!(prepended.at(299), Some(ElementId::new("p.0", 0)));
}

fn verify_utf16_lone_surrogates_and_common_stretch() {
    assert!(!is_well_formed_utf16(&[0xD83D]));
    assert!(!is_well_formed_utf16(&[0xDE00]));
    assert!(is_well_formed_utf16(&[0xD83D, 0xDE00]));

    let st = state_of("hi", "0.0");
    assert_eq!(
        apply_raw_utf16_insert(&st, None, ElementId::new("1.0", 0), &[0xD800], false),
        MutationApplied::Dropped
    );

    let (head, tail) = common_stretch_utf16("x😀y", "x😁y");
    assert_eq!((head, tail), (1, 1));

    let store = SqliteTextStore::open_in_memory().expect("store");
    let owner = ThingTextOwner::new(store, "thing-utf16", "", ThingTextOptions::default());
    owner.start("hello world").expect("start");
    let err = owner
        .replace_utf16("world", &[0xD83D], &mark_of("agent:1"), None)
        .expect_err("lone surrogate replacement refused");
    assert!(matches!(err, TextEngineError::TextSplitsCharacter(_)));
    assert_eq!(owner.read().expect("read").text, "hello world");
}

fn verify_anchors_folds_and_obsolescence() {
    let store = SqliteTextStore::open_in_memory().expect("store");
    let owner = ThingTextOwner::new(store, "thing-anchor", "", ThingTextOptions::default());
    owner.start("one two three").expect("start");

    let mark_a = mark_of("person:a");
    let mark_b = mark_of("person:b");
    let mut a = TextClient::new(&owner.open(&mark_a, None).expect("open a")).expect("client a");
    let mut b = TextClient::new(&owner.open(&mark_b, None).expect("open b")).expect("client b");

    let two = a.anchor(4, 7).expect("anchor two");
    a.edit(&ChangeSet::from_single(4, 8, "", a.text().utf16_len()).expect("del"));
    assert_eq!(a.range_of(&two), AnchorRange::Deleted);
    assert_eq!(
        a.committed_range_of(&two),
        AnchorRange::Range {
            from: 4,
            to: 7,
            anchor: two.clone()
        }
    );

    b.edit(&ChangeSet::from_single(0, 0, "zero ", b.text().utf16_len()).expect("ins"));
    let batch_b = b.send().expect("send b");
    assert_eq!(
        owner
            .edit(
                &mark_b,
                &TextEditArgs {
                    lineage: batch_b.lineage,
                    client: batch_b.client,
                    seq: batch_b.seq,
                    mutations: batch_b.mutations,
                }
            )
            .expect("edit b"),
        TextEdited::Applied
    );
    let new_lineage = owner.force_fold().expect("fold 1");

    let _ = a.receive(&owner.log().expect("log"));
    assert_eq!(a.lineage(), new_lineage);
    assert_eq!(a.range_of(&two), AnchorRange::Deleted);
    let moved = a.committed_range_of(&two);
    let AnchorRange::Range {
        from,
        to,
        anchor: renamed,
    } = moved
    else {
        panic!("expected committed anchor range across fold, got {moved:?}");
    };
    assert_eq!(renamed.lineage, new_lineage);
    assert_eq!(a.committed_text().slice_utf16(from, to).as_deref(), Some("two"));

    assert!(matches!(
        owner.quote(std::slice::from_ref(&two)),
        Err(TextEngineError::TextMoved { .. })
    ));
    assert_eq!(
        owner.quote(std::slice::from_ref(&renamed)).expect("quote renamed"),
        vec![TextQuote::Text {
            from: 9,
            to: 12,
            text: "two".into(),
        }]
    );

    let _ = owner.force_fold().expect("fold 2");
    let _ = a.receive(&owner.log().expect("log 2"));
    assert_eq!(a.committed_range_of(&two), AnchorRange::Lost);
    assert!(matches!(a.committed_range_of(&renamed), AnchorRange::Range { .. }));
}

fn verify_out_of_order_and_foreign_bunch_rejection() {
    let store = SqliteTextStore::open_in_memory().expect("store");
    let owner = ThingTextOwner::new(store, "thing-order", "", ThingTextOptions::default());
    owner.start("abc").expect("start");

    let mark_a = mark_of("person:a");
    let opened = owner.open(&mark_a, None).expect("open a");
    let state = roam_data::things::text::state_of_snapshot(&opened.snapshot).expect("state");

    let bad_row = TextRow::Fold {
        counter: state.counter + 5,
        lineage: "bad".into(),
    };
    assert!(matches!(
        apply_row_checked(&state, &bad_row),
        Err(TextLogError::OutOfOrderCounter { .. })
    ));

    let bad_log = TextLog {
        lineage: state.lineage,
        first: 0,
        rows: vec![bad_row],
    };
    assert!(bad_log.validate_monotonic().is_err());

    let foreign = owner.edit(
        &mark_a,
        &TextEditArgs {
            lineage: opened.snapshot.lineage.clone(),
            client: opened.client,
            seq: 1,
            mutations: vec![Mutation::InsertNew {
                in_word: false,
                after_bunch: None,
                after_counter: 0,
                bunch: "99.0".into(),
                counter: 0,
                text: "hijack".into(),
            }],
        },
    );
    assert!(matches!(foreign, Err(TextEngineError::InvalidArgs(_))));

    let stale = owner
        .edit(
            &mark_a,
            &TextEditArgs {
                lineage: "stale-lineage".into(),
                client: opened.client,
                seq: 1,
                mutations: vec![Mutation::InsertNew {
                    in_word: false,
                    after_bunch: None,
                    after_counter: 0,
                    bunch: format!("{}.0", opened.client),
                    counter: 0,
                    text: "x".into(),
                }],
            },
        )
        .expect("stale lineage resync");
    assert_eq!(stale, TextEdited::Resync);
    assert_eq!(owner.read().expect("read").text, "abc");
}

fn verify_client_coalescing_retry_and_forgotten_member() {
    let store = SqliteTextStore::open_in_memory().expect("store");
    let owner = ThingTextOwner::new(store, "thing-coal", "", ThingTextOptions::default());
    owner.start("abcd").expect("start");
    let mark = mark_of("person:coal");
    let opened = owner.open(&mark, None).expect("open");
    let mut client = TextClient::new(&opened).expect("client");

    client.edit(&ChangeSet::from_single(4, 4, "e", 4).expect("e"));
    client.edit(&ChangeSet::from_single(5, 5, "f", 5).expect("f"));
    client.edit(&ChangeSet::from_single(6, 6, "g", 6).expect("g"));
    let batch = client.send().expect("send");
    assert_eq!(batch.mutations.len(), 1);
    assert_eq!(batch.mutations[0].inserted_text(), "efg");

    let edit_args = TextEditArgs {
        lineage: batch.lineage.clone(),
        client: batch.client,
        seq: batch.seq,
        mutations: batch.mutations.clone(),
    };
    assert_eq!(owner.edit(&mark, &edit_args).expect("first"), TextEdited::Applied);
    client.failed(batch.seq);
    let retry = client.send().expect("retry");
    assert_eq!(retry.seq, batch.seq);
    assert_eq!(owner.edit(&mark, &edit_args).expect("retry"), TextEdited::Applied);
    assert_eq!(owner.read().expect("read").text, "abcdefg");
    let _ = client.receive(&owner.log().expect("log"));
    assert!(!client.pending());

    client.edit(&ChangeSet::from_single(6, 7, "", 7).expect("bs1"));
    client.edit(&ChangeSet::from_single(5, 6, "", 6).expect("bs2"));
    let del_batch = client.send().expect("del batch");
    assert_eq!(del_batch.mutations.len(), 1);
    assert!(matches!(del_batch.mutations[0], Mutation::Delete { length: 2, .. }));

    let paste = format!("{}😀z", "a".repeat(BATCH_TEXT_MAX - 1));
    let mut big_client = TextClient::new(&owner.open(&mark_of("paster"), None).expect("open paster")).expect("paster");
    let base_len = big_client.text().utf16_len();
    big_client.edit(&ChangeSet::from_single(0, 0, &paste, base_len).expect("paste"));
    let b1 = big_client.send().expect("b1");
    big_client.answered(b1.seq);
    let b2 = big_client.send().expect("b2");
    assert!(b1.mutations.iter().map(Mutation::inserted_utf16_len).sum::<usize>() <= BATCH_TEXT_MAX);
    assert_eq!(
        b1.mutations.iter().map(Mutation::inserted_utf16_len).sum::<usize>()
            + b2.mutations.iter().map(Mutation::inserted_utf16_len).sum::<usize>(),
        paste.encode_utf16().count()
    );

    let store2 = SqliteTextStore::open_in_memory().expect("store2");
    let owner2 = ThingTextOwner::new(store2, "thing-forgot", "", ThingTextOptions::default());
    owner2.start("ab").expect("start2");
    let m_a = mark_of("person:forgotten");
    let mut ca = TextClient::new(&owner2.open(&m_a, None).expect("open ca")).expect("ca");
    let mut doc_a = ca.text().clone();
    let cs1 = ChangeSet::from_single(1, 1, "sent", 2).expect("cs1");
    doc_a = cs1.apply(&doc_a).expect("apply1");
    ca.edit(&cs1);
    let b_sent = ca.send().expect("send");
    ca.failed(b_sent.seq);
    let cs2 = ChangeSet::from_single(5, 5, "more", 6).expect("cs2");
    doc_a = cs2.apply(&doc_a).expect("apply2");
    ca.edit(&cs2);
    for i in 0..=(KEEP_MEMBERS + 1) {
        let _ = owner2.open(&mark_of(&format!("evict:{i}")), None).expect("evict open");
    }
    let reopen = owner2.open(&m_a, Some(ca.client())).expect("reopen forgotten");
    assert_ne!(reopen.client, b_sent.client);
    let resynced = ca.resync(&reopen).expect("resync forgotten");
    assert_eq!(resynced.unconfirmed, 1);
    if let Some(ch) = resynced.changes {
        doc_a = ch.apply(&doc_a).expect("apply correction");
    }
    assert_eq!(doc_a.as_string(), ca.text().as_string());
    assert!(ca.text().as_string().contains("more"));
    assert!(!ca.text().as_string().contains("sent"));

    let mut st = roam_data::things::text::fresh_owner_state("x", "l1".into());
    for i in 0..(KEEP_MEMBERS + 20) {
        let (step, _) = joined(&st, &format!("m{i}"));
        st = step.state;
    }
    assert_eq!(st.members.len(), KEEP_MEMBERS);
}

fn verify_server_replace_set_text_and_store_retire() {
    let store = SqliteTextStore::open_in_memory().expect("store");
    let owner = ThingTextOwner::new(store.clone(), "doc-1", "", ThingTextOptions::default());
    assert!(owner.start("alpha beta gamma").expect("start"));
    assert!(!owner.start("ignored").expect("second start false"));

    let written = owner
        .replace(
            &[TextReplacement {
                old: "beta".into(),
                new: "BETA😀".into(),
            }],
            &mark_of("agent:1"),
            Some("sess-1"),
        )
        .expect("replace");
    assert_eq!(written.text, "alpha BETA😀 gamma");
    let cursors = owner.drain_cursors();
    assert_eq!(cursors.len(), 1);
    assert_eq!(
        cursors[0].owner,
        CursorOwner::Agent {
            session: "sess-1".into()
        }
    );

    let base = "alpha BETA😀 gamma";
    owner
        .replace(
            &[TextReplacement {
                old: "alpha".into(),
                new: "ALPHA".into(),
            }],
            &mark_of("agent:2"),
            None,
        )
        .expect("concurrent edit");
    let merged = owner
        .set_text("alpha BETA😀 GAMMA", Some(base), &mark_of("server"), None)
        .expect("three-way set_text");
    assert_eq!(merged.text, "ALPHA BETA😀 GAMMA");

    let sub = ThingTextOwner::new(store.clone(), "doc-1", "note-a", ThingTextOptions::default());
    sub.start("sub text").expect("sub start");
    assert_eq!(store.tracked_keys("doc-1").expect("keys"), vec!["note-a"]);
    store.retire("doc-1", None).expect("retire all");
    assert!(store.read_log("doc-1").expect("log gone").lineage.is_empty());
    assert!(store.read_log("doc-1/note-a").expect("sub log gone").lineage.is_empty());

    let rope = RopeText::from_text("hello");
    let cs = ChangeSet::of(&[ChangeSpec::replace(1, 4, "a")], 5).expect("cs");
    assert_eq!(cs.apply(&rope).expect("apply").as_string(), "hao");
}
