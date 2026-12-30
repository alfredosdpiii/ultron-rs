use roam_data::index::*;
use rusqlite::Connection;
use std::collections::BTreeSet;
use tempfile::tempdir_in;

fn make_entry(
    session_id: &str,
    seq: u64,
    branch_id: &str,
    role: &str,
    content: &str,
    created_at_ms: u64,
) -> IndexableEntry {
    IndexableEntry {
        session_id: session_id.to_owned(),
        seq,
        entry_id: format!("e-{seq}"),
        branch_id: branch_id.to_owned(),
        role: role.to_owned(),
        author_id: Some("alice".to_owned()),
        content: content.to_owned(),
        created_at_ms,
    }
}

fn main_branch() -> BranchInfo {
    BranchInfo {
        id: "main".to_owned(),
        parent_branch_id: None,
        fork_seq: 0,
    }
}

fn assert_parity(store: &SearchIndexStore, sources: &[ConversationSource], query: &SearchQuery) {
    let idx_page = store.search(query).expect("indexed search");
    let scan_page = full_scan_search(sources, query).expect("full scan search");
    assert_eq!(idx_page, scan_page, "parity mismatch for query={query:?}");
}

#[test]
fn parity_pagination_snippets_unicode_cjk_emoji_diacritics() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let db_path = dir.path().join("server/search.sqlite");
    let store = SearchIndexStore::open(&db_path).expect("open index");

    let sources = vec![
        ConversationSource {
            session_id: "s1".to_owned(),
            active_branch_id: "main".to_owned(),
            branches: vec![main_branch()],
            entries: vec![
                make_entry("s1", 1, "main", "user", "Check café résumé and next/diff.ts", 1000),
                make_entry(
                    "s1",
                    2,
                    "main",
                    "assistant",
                    "東京タワーの検索履歴を確認しました 🚀",
                    2000,
                ),
                make_entry("s1", 3, "main", "user", "Alpha beta gamma deploy pipeline", 3000),
                make_entry("s1", 4, "main", "assistant", "Alpha deployment succeeded 🚀", 4000),
                make_entry("s1", 5, "main", "user", "Café au lait without accent cafe", 5000),
            ],
            deleted: false,
        },
        ConversationSource {
            session_id: "s2".to_owned(),
            active_branch_id: "main".to_owned(),
            branches: vec![main_branch()],
            entries: vec![
                make_entry("s2", 1, "main", "user", "Alpha beta secret in s2", 3500),
                make_entry("s2", 2, "main", "assistant", "Another alpha note", 4500),
            ],
            deleted: false,
        },
    ];

    let report = store.sync_conversations(&sources, 9000).expect("sync");
    assert!(!report.rebuilt);
    assert_eq!(report.entries_indexed, 7);

    // Diacritics preserved (café != cafe)
    assert_parity(
        &store,
        &sources,
        &SearchQuery {
            query: "café".to_owned(),
            limit: 10,
            ..Default::default()
        },
    );
    let cafe_hits = store
        .search(&SearchQuery {
            query: "café".to_owned(),
            limit: 10,
            ..Default::default()
        })
        .expect("café search");
    assert_eq!(cafe_hits.total_hits, 2);

    // CJK ordered substring match inside sentence
    assert_parity(
        &store,
        &sources,
        &SearchQuery {
            query: "検索履歴".to_owned(),
            limit: 10,
            ..Default::default()
        },
    );
    let cjk = store
        .search(&SearchQuery {
            query: "検索履歴".to_owned(),
            limit: 10,
            ..Default::default()
        })
        .expect("cjk search");
    assert_eq!(cjk.total_hits, 1);
    assert!(cjk.hits[0].snippet.contains("[[検索履歴]]"));

    // Emoji search
    assert_parity(
        &store,
        &sources,
        &SearchQuery {
            query: "🚀".to_owned(),
            limit: 10,
            ..Default::default()
        },
    );

    // Punctuation phrase
    assert_parity(
        &store,
        &sources,
        &SearchQuery {
            query: "next/diff.ts".to_owned(),
            limit: 10,
            ..Default::default()
        },
    );

    // Keyset pagination across multiple pages (limit = 2)
    let mut cursor: Option<String> = None;
    let mut all_ids = Vec::new();
    for _ in 0..5 {
        let q = SearchQuery {
            query: "alpha".to_owned(),
            limit: 2,
            cursor: cursor.clone(),
            ..Default::default()
        };
        assert_parity(&store, &sources, &q);
        let page = store.search(&q).expect("paged search");
        for h in &page.hits {
            all_ids.push((h.session_id.clone(), h.seq));
        }
        if !page.has_more {
            break;
        }
        cursor = page.next_cursor;
    }
    assert_eq!(
        all_ids,
        vec![
            ("s2".to_owned(), 2),
            ("s1".to_owned(), 4),
            ("s2".to_owned(), 1),
            ("s1".to_owned(), 3),
        ]
    );

    // Authorized session filter hides s2 completely
    let mut only_s1 = BTreeSet::new();
    only_s1.insert("s1".to_owned());
    assert_parity(
        &store,
        &sources,
        &SearchQuery {
            query: "alpha".to_owned(),
            session_filter: Some(only_s1),
            limit: 10,
            ..Default::default()
        },
    );
}

#[test]
fn branch_lineage_excludes_orphaned_branches_by_default() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let store = SearchIndexStore::open(&dir.path().join("search.sqlite")).expect("open");

    let sources = vec![ConversationSource {
        session_id: "s1".to_owned(),
        active_branch_id: "feat".to_owned(),
        branches: vec![
            main_branch(),
            BranchInfo {
                id: "feat".to_owned(),
                parent_branch_id: Some("main".to_owned()),
                fork_seq: 2,
            },
            BranchInfo {
                id: "orphan".to_owned(),
                parent_branch_id: Some("main".to_owned()),
                fork_seq: 1,
            },
        ],
        entries: vec![
            make_entry("s1", 1, "main", "user", "shared root marker", 100),
            make_entry("s1", 2, "main", "assistant", "fork point marker", 200),
            make_entry("s1", 3, "main", "user", "post-fork main marker", 300),
            make_entry("s1", 4, "feat", "user", "active branch marker", 400),
            make_entry("s1", 5, "orphan", "user", "orphaned branch marker", 500),
        ],
        deleted: false,
    }];

    store.sync_conversations(&sources, 1000).expect("sync");

    let q_active = SearchQuery {
        query: "marker".to_owned(),
        limit: 10,
        ..Default::default()
    };
    assert_parity(&store, &sources, &q_active);
    let active_hits = store.search(&q_active).expect("active search");
    let seqs: Vec<u64> = active_hits.hits.iter().map(|h| h.seq).collect();
    assert_eq!(seqs, vec![4, 2, 1]);

    // Explicitly querying orphan branch sees orphan + main<=1
    let q_orphan = SearchQuery {
        query: "marker".to_owned(),
        branch_id: Some("orphan".to_owned()),
        limit: 10,
        ..Default::default()
    };
    assert_parity(&store, &sources, &q_orphan);
    let orphan_hits = store.search(&q_orphan).expect("orphan search");
    let orphan_seqs: Vec<u64> = orphan_hits.hits.iter().map(|h| h.seq).collect();
    assert_eq!(orphan_seqs, vec![5, 1]);
}

#[test]
fn deletes_schema_mismatch_corrupt_and_interrupted_rebuild() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let db_path = dir.path().join("server/search.sqlite");
    let store = SearchIndexStore::open(&db_path).expect("open");

    let mut sources = vec![ConversationSource {
        session_id: "s1".to_owned(),
        active_branch_id: "main".to_owned(),
        branches: vec![main_branch()],
        entries: vec![
            make_entry("s1", 1, "main", "user", "first needle", 100),
            make_entry("s1", 2, "main", "assistant", "second needle", 200),
        ],
        deleted: false,
    }];
    store.sync_conversations(&sources, 1000).expect("sync");
    assert_eq!(
        store
            .search(&SearchQuery {
                query: "needle".to_owned(),
                limit: 10,
                ..Default::default()
            })
            .expect("search")
            .total_hits,
        2
    );

    // Interrupted rebuild writes a staging file without affecting live index
    let staging = store.write_interrupted_staging_file(&sources, 1500).expect("staging");
    assert!(staging.exists());
    assert_eq!(
        store
            .search(&SearchQuery {
                query: "needle".to_owned(),
                limit: 10,
                ..Default::default()
            })
            .expect("live still intact")
            .total_hits,
        2
    );
    let _ = std::fs::remove_file(&staging);

    // Deleting an entry repairs the conversation cleanly
    sources[0].entries.pop();
    store.sync_conversations(&sources, 2000).expect("repair delete");
    assert_parity(
        &store,
        &sources,
        &SearchQuery {
            query: "needle".to_owned(),
            limit: 10,
            ..Default::default()
        },
    );
    let st = store.status(None).expect("status");
    assert_eq!(st.watermarks[0].last_indexed_seq, 1);

    // Schema mismatch triggers automatic atomic rebuild
    {
        let conn = Connection::open(&db_path).expect("open raw");
        conn.execute("UPDATE search_meta SET value = '999' WHERE key = 'schema_version'", [])
            .expect("bump schema");
    }
    let reopened = SearchIndexStore::open(&db_path).expect("reopen mismatch");
    assert!(reopened.needs_rebuild());
    let rep = reopened.sync_conversations(&sources, 3000).expect("auto rebuild");
    assert!(rep.rebuilt);
    assert!(!reopened.needs_rebuild());
    assert_parity(
        &reopened,
        &sources,
        &SearchQuery {
            query: "needle".to_owned(),
            limit: 10,
            ..Default::default()
        },
    );

    // Corrupt file triggers automatic atomic rebuild on reopen
    std::fs::write(&db_path, b"not a valid sqlite database").expect("corrupt file");
    let reopened_corrupt = SearchIndexStore::open(&db_path).expect("reopen corrupt");
    assert!(reopened_corrupt.needs_rebuild());
    let rep2 = reopened_corrupt
        .sync_conversations(&sources, 4000)
        .expect("rebuild corrupt");
    assert!(rep2.rebuilt);
    assert_eq!(
        reopened_corrupt
            .search(&SearchQuery {
                query: "needle".to_owned(),
                limit: 10,
                ..Default::default()
            })
            .expect("search after corrupt rebuild")
            .total_hits,
        1
    );

    // Conversation deletion purges all indexed entries & watermarks
    sources[0].deleted = true;
    reopened_corrupt
        .sync_conversations(&sources, 5000)
        .expect("purge deleted");
    assert_eq!(reopened_corrupt.status(None).expect("status").indexed_entries, 0);
}
