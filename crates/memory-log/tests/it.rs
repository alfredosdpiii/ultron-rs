#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]
use std::fs;

use memory_log::{Error, EventFilter, EventRef, MemoryStore, NewEvent};
use serde_json::{Map, json};
use tempfile::tempdir;

fn make_event(ts_ms: i64, role: &str, kind: &str, text: &str) -> NewEvent {
    NewEvent {
        ts_ms,
        role: role.to_string(),
        kind: kind.to_string(),
        text: text.to_string(),
        meta: Map::new(),
    }
}

#[test]
fn append_and_rebuild_offsets() {
    let dir = tempdir().unwrap();
    let mut store = MemoryStore::open(dir.path()).unwrap();

    for seq in 0..5 {
        let stored = store
            .append(
                "sess-alpha",
                make_event(1000 + seq, "user", "message", &format!("turn number {seq}")),
            )
            .unwrap();
        assert_eq!(stored.seq, seq as u64);
    }

    let window = store.sessions_read("sess-alpha", 1, 3).unwrap();
    let seqs: Vec<u64> = window.iter().map(|event| event.seq).collect();
    assert_eq!(seqs, vec![1, 2, 3]);
    assert_eq!(window[1].text, "turn number 2");

    // Delete the .idx file to verify transparent offset rebuild on next read/reopen.
    let idx_path = dir.path().join("sessions/sess-alpha.idx");
    fs::remove_file(&idx_path).unwrap();

    let reopened = MemoryStore::open(dir.path()).unwrap();
    let rebuilt = reopened.sessions_read("sess-alpha", 2, 4).unwrap();
    assert_eq!(rebuilt.len(), 3);
    assert_eq!(rebuilt[0].seq, 2);
    assert_eq!(rebuilt[2].seq, 4);
    assert!(idx_path.is_file());
}

#[test]
fn rejects_invalid_session_ids() {
    let dir = tempdir().unwrap();
    let mut store = MemoryStore::open(dir.path()).unwrap();

    for bad_id in ["", "../escape", "a/b", r"a\b", "bad id"] {
        let err = store
            .append(bad_id, make_event(10, "user", "message", "hello"))
            .unwrap_err();
        assert!(matches!(err, Error::InvalidSessionId(_)));
    }
}

#[test]
fn bm25_search_and_snippets() {
    let dir = tempdir().unwrap();
    let mut store = MemoryStore::open(dir.path()).unwrap();

    store
        .append(
            "sess-1",
            make_event(100, "user", "message", "I moved into a flat in Lisbon near Alfama"),
        )
        .unwrap();
    store
        .append(
            "sess-1",
            make_event(200, "assistant", "message", "Noted your Europe/Lisbon timezone"),
        )
        .unwrap();
    store
        .append(
            "sess-2",
            make_event(
                300,
                "user",
                "message",
                "After migration the table items_g2 has prc_v2 for electronics pricing — café check",
            ),
        )
        .unwrap();

    let hits = store.sessions_search("items_g2 prc_v2", None, 5);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, "sess-2");
    assert_eq!(hits[0].seq, 0);
    assert!(hits[0].score > 0.0);
    assert!(hits[0].snippet.contains("prc_v2"));

    let scoped = store.sessions_search("Lisbon", Some("sess-1"), 5);
    assert_eq!(scoped.len(), 2);
    assert!(scoped.iter().all(|hit| hit.session_id == "sess-1"));

    let empty = store.sessions_search("Lisbon", Some("sess-2"), 5);
    assert!(empty.is_empty());
}

#[test]
fn list_sessions_and_summaries() {
    let dir = tempdir().unwrap();
    let mut store = MemoryStore::open(dir.path()).unwrap();

    store
        .append("old-sess", make_event(100, "user", "message", "early"))
        .unwrap();
    store
        .append("new-sess", make_event(500, "user", "message", "later"))
        .unwrap();
    store
        .set_session_summary("new-sess", "Discussed schema migration to items_g2")
        .unwrap();

    let all = store.sessions_list(None, None);
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].session_id, "new-sess");
    assert_eq!(
        all[0].summary.as_deref(),
        Some("Discussed schema migration to items_g2")
    );

    let recent = store.sessions_list(Some(300), None);
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].session_id, "new-sess");

    let reopened = MemoryStore::open(dir.path()).unwrap();
    let persisted = reopened.sessions_list(Some(300), None);
    assert_eq!(
        persisted[0].summary.as_deref(),
        Some("Discussed schema migration to items_g2")
    );
}

#[test]
fn structured_event_filter() {
    let dir = tempdir().unwrap();
    let mut store = MemoryStore::open(dir.path()).unwrap();

    store
        .append("s1", make_event(10, "user", "message", "check prc_usd"))
        .unwrap();
    store
        .append("s1", make_event(20, "tool", "sql", "SELECT AVG(prc_v2) FROM items_g2"))
        .unwrap();
    store
        .append("s1", make_event(30, "tool", "sql", "SELECT COUNT(*) FROM items_g2"))
        .unwrap();

    let matched = store
        .sessions_filter(&EventFilter {
            session_id: Some("s1".to_string()),
            role: Some("tool".to_string()),
            regex: Some(r"prc_v\d+".to_string()),
            from_seq: Some(1),
            to_seq: Some(2),
            limit: Some(5),
            ..EventFilter::default()
        })
        .unwrap();

    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].event.seq, 1);
    assert_eq!(matched[0].event.kind, "sql");
}

#[test]
fn hot_cache_ttl_and_invalidation() {
    let dir = tempdir().unwrap();
    let mut store = MemoryStore::open(dir.path()).unwrap();

    let cite_loc = EventRef::new("sess-1", 42);
    let cite_coffee = EventRef::new("sess-2", 7);

    store
        .cache_put(
            "user.timezone",
            json!("Europe/Lisbon"),
            vec![cite_loc.clone()],
            1000,
            None,
        )
        .unwrap();
    store
        .cache_put("user.coffee", json!("Blue Bottle"), vec![cite_coffee], 1000, Some(2000))
        .unwrap();

    // Access user.timezone twice so it ranks above user.coffee.
    assert!(store.cache_get("user.timezone", 1100).unwrap().is_some());
    assert!(store.cache_get("user.timezone", 1200).unwrap().is_some());

    let hot = store.hot_cache(1500, 10);
    assert_eq!(hot.len(), 2);
    assert_eq!(hot[0].key, "user.timezone");
    assert_eq!(hot[0].access_count, 2);

    // Past TTL (2000), user.coffee expires and is omitted.
    assert!(store.cache_get("user.coffee", 2500).unwrap().is_none());
    assert_eq!(store.hot_cache(2500, 10).len(), 1);

    // Persists across reopen and invalidates cleanly by L2 citation.
    let mut reopened = MemoryStore::open(dir.path()).unwrap();
    assert_eq!(reopened.hot_cache(2500, 10).len(), 1);

    let removed = reopened.cache_invalidate_citing(&cite_loc).unwrap();
    assert_eq!(removed, 1);
    assert!(reopened.hot_cache(2500, 10).is_empty());
}

#[test]
fn persisted_index_loads_incrementally() {
    let dir = tempdir().unwrap();
    {
        let mut first = MemoryStore::open(dir.path()).unwrap();
        first
            .append("s-inc", make_event(100, "user", "message", "initial Lisbon note"))
            .unwrap();
        first.save_index().unwrap();
    }
    assert!(dir.path().join("index.v2").is_file());
    assert!(
        !dir.path().join("index.bin").exists(),
        "index.bin belongs to older binaries"
    );

    // Append a second event via lazy open (without rebuilding), then reopen and search both.
    {
        let mut lazy = MemoryStore::open_lazy(dir.path()).unwrap();
        lazy.append("s-inc", make_event(200, "user", "message", "follow-up Alfama note"))
            .unwrap();
    }

    let reopened = MemoryStore::open(dir.path()).unwrap();
    assert_eq!(reopened.sessions_search("Lisbon", None, 5).len(), 1);
    assert_eq!(reopened.sessions_search("Alfama", None, 5).len(), 1);
}

#[test]
fn concurrent_saves_leave_a_readable_index() {
    let dir = tempdir().unwrap();
    let mut reader = MemoryStore::open(dir.path()).unwrap();
    reader
        .append("s-base", make_event(1, "user", "message", "baseline Porto note"))
        .unwrap();
    reader.save_index().unwrap();
    let reader = MemoryStore::open(dir.path()).unwrap();

    std::thread::scope(|scope| {
        for writer in 0..4 {
            let root = dir.path();
            scope.spawn(move || {
                let mut store = MemoryStore::open(root).unwrap();
                for round in 0..10 {
                    store
                        .append(
                            &format!("s-{writer}"),
                            make_event(10 + round, "user", "message", &format!("writer{writer} round{round}")),
                        )
                        .unwrap();
                    store.save_index().unwrap();
                }
            });
        }
    });

    assert_eq!(
        reader.sessions_search("Porto", None, 5).len(),
        1,
        "a store keeps searching the snapshot it opened after others rename new ones over it"
    );
    let leftovers: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "temp files left behind: {leftovers:?}");
    let reopened = MemoryStore::open(dir.path()).unwrap();
    for writer in 0..4 {
        assert_eq!(
            reopened.sessions_search(&format!("writer{writer}"), None, 20).len(),
            10,
            "every event of writer {writer} is searchable after racing saves"
        );
    }
}

#[path = "pbt_belief_cache.rs"]
mod pbt_belief_cache;
