use super::chord_tempdir;
use chord_delta::{Op, Seg};
use roam_data::{
    ChordSqliteStore, ChordStoreError, DocumentAddress, DocumentHistory, DocumentSpec, SqliteOpenOptions,
    schema_fingerprint,
};
use serde_json::json;

pub fn document_lifecycle_lineage_optimistic_concurrency_and_hosts() {
    let dir = chord_tempdir();
    let db_path = dir.path().join("docs.sqlite");
    let store = ChordSqliteStore::open(&db_path, SqliteOpenOptions::normal()).expect("open");

    let addr = DocumentAddress::new("owner1", "ns1", "profile", "alice");
    let fp_v1 = schema_fingerprint(&json!({ "v": 1, "fields": ["name", "count"] }));
    let fp_v2 = schema_fingerprint(&json!({ "v": 2, "fields": ["name", "count", "bio"] }));
    let spec_v1 = DocumentSpec::new(1, fp_v1.clone(), DocumentHistory::Rewindable).with_checkpoint_every(2);
    let spec_v2 = DocumentSpec::new(2, fp_v2, DocumentHistory::Rewindable).with_checkpoint_every(2);

    let r1 = store
        .create_document(&addr, &spec_v1, &json!({ "name": "Alice", "count": 0 }), Some("m1"))
        .expect("create inc1");
    assert_eq!(r1.id, 2);
    assert_eq!(r1.revision, 1);
    assert!(matches!(
        store.create_document(&addr, &spec_v1, &json!({}), None),
        Err(ChordStoreError::UniqueViolation(_))
    ));

    let (seq1, r2) = store
        .change_document(
            r1.id,
            r1.revision,
            &spec_v1,
            &[Op::Set(vec![Seg::Key("count".to_owned())], json!(1))],
            &json!({ "name": "Alice", "count": 1 }),
            false,
        )
        .expect("delta 1");
    assert_eq!(r2.revision, 2);

    assert!(matches!(
        store.change_document(
            r1.id,
            1,
            &spec_v1,
            &[Op::Set(vec![Seg::Key("count".to_owned())], json!(99))],
            &json!({ "name": "Alice", "count": 99 }),
            false,
        ),
        Err(ChordStoreError::RevisionConflict {
            document_id: 2,
            expected_revision: 1
        })
    ));

    let (seq2, r3) = store
        .change_document(
            r2.id,
            r2.revision,
            &spec_v1,
            &[Op::Set(vec![Seg::Key("count".to_owned())], json!(2))],
            &json!({ "name": "Alice", "count": 2 }),
            false,
        )
        .expect("delta 2");
    let loaded_mid = store.load_document(&addr, &spec_v1).expect("load").expect("present");
    assert_eq!(loaded_mid.value, json!({ "name": "Alice", "count": 2 }));
    assert_eq!(loaded_mid.deltas_since_base, 2);

    let (seq3, r4) = store
        .change_document(
            r3.id,
            r3.revision,
            &spec_v1,
            &[Op::Set(vec![Seg::Key("count".to_owned())], json!(3))],
            &json!({ "name": "Alice", "count": 3 }),
            false,
        )
        .expect("checkpoint base");
    let loaded_ckpt = store
        .load_document(&addr, &spec_v1)
        .expect("load ckpt")
        .expect("present");
    assert_eq!(loaded_ckpt.deltas_since_base, 0);
    assert_eq!(loaded_ckpt.value, json!({ "name": "Alice", "count": 3 }));

    let (_seq4, r5) = store
        .change_document(
            r4.id,
            r4.revision,
            &spec_v2,
            &[],
            &json!({ "name": "Alice", "count": 3, "bio": "dev" }),
            false,
        )
        .expect("upgrade to v2");
    assert!(matches!(
        store.load_document(&addr, &spec_v1),
        Err(ChordStoreError::DowngradeRefused {
            stored_version: 2,
            code_version: 1,
            ..
        })
    ));
    let drifted_v2 = DocumentSpec::new(2, "deadbeef00000000", DocumentHistory::Rewindable);
    assert!(matches!(
        store.load_document(&addr, &drifted_v2),
        Err(ChordStoreError::FingerprintMismatch { version: 2, .. })
    ));

    let retire_seq = store.retire_document(r5.id, r5.revision).expect("retire inc1");
    assert!(store.find_document(&addr).expect("find").is_none());

    let inc2 = store
        .create_document(
            &addr,
            &spec_v2,
            &json!({ "name": "Alice2", "count": 100, "bio": "new" }),
            None,
        )
        .expect("create inc2");
    assert_eq!(inc2.id, 3);

    assert_eq!(
        store
            .load_document_at_seq(&addr, &spec_v2, seq1)
            .expect("at seq1")
            .expect("present")
            .value,
        json!({ "name": "Alice", "count": 1 })
    );
    assert_eq!(
        store
            .load_document_at_seq(&addr, &spec_v2, seq2)
            .expect("at seq2")
            .expect("present")
            .value,
        json!({ "name": "Alice", "count": 2 })
    );
    assert_eq!(
        store
            .load_document_at_seq(&addr, &spec_v2, seq3)
            .expect("at seq3")
            .expect("present")
            .value,
        json!({ "name": "Alice", "count": 3 })
    );
    assert!(
        store
            .load_document_at_seq(&addr, &spec_v2, retire_seq)
            .expect("at exact retire")
            .is_none(),
        "incarnation lifetime must be half-open [created_at, retired_at)"
    );
    assert_eq!(
        store
            .load_document(&addr, &spec_v2)
            .expect("live inc2")
            .expect("present")
            .value,
        json!({ "name": "Alice2", "count": 100, "bio": "new" })
    );
    assert_eq!(store.list_document_incarnations(&addr).expect("incarnations").len(), 2);

    let none_addr = DocumentAddress::new("owner1", "ns1", "ephemeral", "e1");
    let none_spec = DocumentSpec::new(1, fp_v1.clone(), DocumentHistory::None);
    let n1 = store
        .create_document(&none_addr, &none_spec, &json!({ "x": 1 }), None)
        .expect("create none");
    store.retire_document(n1.id, n1.revision).expect("retire none");
    assert!(
        store
            .list_document_incarnations(&none_addr)
            .expect("inc none")
            .is_empty()
    );

    let latest_addr = DocumentAddress::new("owner1", "ns1", "latest_kind", "l1");
    let latest_spec = DocumentSpec::new(1, fp_v1.clone(), DocumentHistory::Latest);
    let l1 = store
        .create_document(&latest_addr, &latest_spec, &json!({ "x": 1 }), None)
        .expect("create latest");
    let l_retire = store.retire_document(l1.id, l1.revision).expect("retire latest");
    let l_incs = store.list_document_incarnations(&latest_addr).expect("inc latest");
    assert_eq!(l_incs.len(), 1);
    assert_eq!(l_incs[0].retired_at, Some(l_retire));
    assert!(matches!(
        store.load_document_at_seq(&latest_addr, &latest_spec, l1.created_at),
        Err(ChordStoreError::NotFound(_))
    ));

    let host_addr = DocumentAddress::new("owner1", "ns2", "session", "host:ws-42");
    let host_spec = DocumentSpec::new(1, fp_v1, DocumentHistory::Latest).with_host_keyed(true);
    let hdoc = store
        .create_document(&host_addr, &host_spec, &json!({ "open": true }), None)
        .expect("create host doc");
    assert_eq!(hdoc.host.as_deref(), Some("host:ws-42"));
    assert!(matches!(
        store.load_document(
            &host_addr,
            &DocumentSpec::new(1, host_spec.fingerprint, DocumentHistory::Latest)
        ),
        Err(ChordStoreError::HostMismatch(_))
    ));

    let by_host = store.list_documents_by_host("host:ws-42", 0, 10).expect("list by host");
    assert_eq!(by_host.len(), 1);
    assert_eq!(by_host[0].id, hdoc.id);

    let by_scope = store
        .list_documents_by_scope("owner1", "ns1", Some("profile"), 0, 10)
        .expect("list by scope");
    assert_eq!(by_scope.len(), 1);
    assert_eq!(by_scope[0].id, inc2.id);
}
