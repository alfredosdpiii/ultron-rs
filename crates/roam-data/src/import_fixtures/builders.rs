//! Concrete fixture builders for PR-56 versioned import scenarios.

use super::{
    FixtureBuildResult, FixtureError, LOCKED_SECRET_SENTINEL, LOCKED_TOKEN_SENTINEL, PRE_RESET_BUILD_PIN,
    PRE_RESET_STORE_SCHEMA, RESET_STORE_SCHEMA,
};
use crate::schema::apply_chord_store_schema;
use rusqlite::{Connection, params};
use std::fs;
use std::path::{Path, PathBuf};

fn init_base_store(db_path: &Path, schema_version: u32) -> Result<Connection, FixtureError> {
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(db_path)?;
    apply_chord_store_schema(&conn).map_err(|err| FixtureError::Schema(err.to_string()))?;
    conn.execute(
        "UPDATE chord_store_schema SET version = ?1 WHERE singleton = 1",
        [i64::from(schema_version)],
    )?;
    Ok(conn)
}

fn seed_pre_reset_catalog(conn: &Connection) -> Result<(), FixtureError> {
    let tables = [
        (
            "pi.things.store:pi.things.things",
            r#"{"origin":"ultron-roam","version":4,"fingerprint":"fp_things_v4","columns":{"id":{"type":"text"},"kind":{"type":"text"},"source":{"type":"json","version":2,"fingerprint":"2f5bb77499b59555"},"managedBy":{"type":"json","version":2,"fingerprint":"0c9479eabb60661f"}},"key":["id"],"indexes":{}}"#,
        ),
        (
            "pi.things.store:pi.things.secrets",
            r#"{"origin":"ultron-roam","version":3,"fingerprint":"fp_secrets_v3","columns":{"id":{"type":"text"},"owner":{"type":"text"},"label":{"type":"text"},"locked":{"type":"integer"},"payload":{"type":"text"}},"key":["id"],"indexes":{}}"#,
        ),
        (
            "pi.things.store:pi.things.pending-secrets",
            r#"{"origin":"ultron-roam","version":2,"fingerprint":"fp_pending_secrets_v2","columns":{"id":{"type":"text"},"owner":{"type":"text"},"label":{"type":"text"},"locked":{"type":"integer"},"payload":{"type":"text"}},"key":["id"],"indexes":{}}"#,
        ),
        (
            "pi.things.store:pi.things.roles",
            r#"{"origin":"ultron-roam","version":2,"fingerprint":"fp_roles_v2","columns":{"sourceKey":{"type":"text"},"partyKey":{"type":"text"},"role":{"type":"text"}},"key":["sourceKey","partyKey"],"indexes":{}}"#,
        ),
        (
            "pi.markdown-documents.store:pi.markdown-documents.versions",
            r#"{"origin":"ultron-roam","version":2,"fingerprint":"fp_md_versions_v2","columns":{"docId":{"type":"text"},"rev":{"type":"integer"},"body":{"type":"text"}},"key":["docId","rev"],"indexes":{}}"#,
        ),
        (
            "pi.notes.store:pi.notes.items",
            r#"{"origin":"ultron-roam","version":2,"fingerprint":"fp_notes_v2","columns":{"id":{"type":"text"},"body":{"type":"text"}},"key":["id"],"indexes":{}}"#,
        ),
        (
            "pi.sessions.store:pi.sessions.graph",
            r#"{"origin":"ultron-roam","version":3,"fingerprint":"fp_sessions_graph_v3","columns":{"sessionId":{"type":"text"},"parentId":{"type":"text"},"branch":{"type":"text"},"title":{"type":"text"}},"key":["sessionId"],"indexes":{}}"#,
        ),
    ];

    for (name, def) in tables {
        conn.execute(
            "INSERT OR REPLACE INTO chord_tables (name, definition) VALUES (?1, ?2)",
            params![name, def],
        )?;
    }
    Ok(())
}

fn seed_pre_reset_core_tables(conn: &Connection) -> Result<(), FixtureError> {
    seed_pre_reset_catalog(conn)?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS "pi.things.store:pi.things.things" (
            id TEXT PRIMARY KEY,
            kind TEXT NOT NULL,
            source TEXT NOT NULL,
            managedBy TEXT NOT NULL,
            "$v" INTEGER NOT NULL DEFAULT 4
        );
        CREATE TABLE IF NOT EXISTS "pi.things.store:pi.things.secrets" (
            id TEXT PRIMARY KEY,
            owner TEXT NOT NULL,
            label TEXT NOT NULL,
            locked INTEGER NOT NULL DEFAULT 0,
            payload TEXT NOT NULL,
            "$v" INTEGER NOT NULL DEFAULT 3
        );
        CREATE TABLE IF NOT EXISTS "pi.things.store:pi.things.pending-secrets" (
            id TEXT PRIMARY KEY,
            owner TEXT NOT NULL,
            label TEXT NOT NULL,
            locked INTEGER NOT NULL DEFAULT 0,
            payload TEXT NOT NULL,
            "$v" INTEGER NOT NULL DEFAULT 2
        );
        CREATE TABLE IF NOT EXISTS "pi.things.store:pi.things.roles" (
            sourceKey TEXT NOT NULL,
            partyKey TEXT NOT NULL,
            role TEXT NOT NULL,
            "$v" INTEGER NOT NULL DEFAULT 2,
            PRIMARY KEY (sourceKey, partyKey)
        );
        CREATE TABLE IF NOT EXISTS "pi.markdown-documents.store:pi.markdown-documents.versions" (
            docId TEXT NOT NULL,
            rev INTEGER NOT NULL,
            body TEXT NOT NULL,
            PRIMARY KEY (docId, rev)
        );
        CREATE TABLE IF NOT EXISTS "pi.notes.store:pi.notes.items" (
            id TEXT PRIMARY KEY,
            body TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS "pi.sessions.store:pi.sessions.graph" (
            sessionId TEXT PRIMARY KEY,
            parentId TEXT,
            branch TEXT NOT NULL,
            title TEXT NOT NULL,
            "$v" INTEGER NOT NULL DEFAULT 3
        );
        "#,
    )?;
    seed_pre_reset_rows(conn)
}

fn seed_pre_reset_rows(conn: &Connection) -> Result<(), FixtureError> {
    conn.execute(
        r#"INSERT OR REPLACE INTO "pi.things.store:pi.things.things" (id, kind, source, managedBy, "$v")
           VALUES (?1, ?2, ?3, ?4, 4)"#,
        params![
            "thing-1",
            "pi.sessions.session",
            r#"{"kind":"provider","provider":"github","name":"synced-group"}"#,
            r#"{"kind":"provider","provider":"github","name":"synced-group"}"#,
        ],
    )?;
    conn.execute(
        r#"INSERT OR REPLACE INTO "pi.things.store:pi.things.secrets" (id, owner, label, locked, payload, "$v")
           VALUES (?1, ?2, ?3, 0, ?4, 3)"#,
        params!["sec-1", "owner-alice", "api-key", "enc:v1:opaque-blob-1"],
    )?;
    conn.execute(
        r#"INSERT OR REPLACE INTO "pi.things.store:pi.things.pending-secrets" (id, owner, label, locked, payload, "$v")
           VALUES (?1, ?2, ?3, 0, ?4, 2)"#,
        params!["sec-2", "owner-alice", "pending-key", "enc:v1:opaque-blob-2"],
    )?;
    conn.execute_batch(
        r#"
        INSERT OR REPLACE INTO "pi.things.store:pi.things.roles" (sourceKey, partyKey, role, "$v")
        VALUES ('system/maker', 'agent/helper-1', 'maker', 2), ('system/maker', 'user/alice', 'maker', 2);
        INSERT OR REPLACE INTO "pi.markdown-documents.store:pi.markdown-documents.versions" (docId, rev, body)
        VALUES ('doc-1', 1, 'obsolete version snapshot');
        INSERT OR REPLACE INTO "pi.notes.store:pi.notes.items" (id, body)
        VALUES ('note-1', 'obsolete built-in note');
        INSERT OR REPLACE INTO "pi.sessions.store:pi.sessions.graph" (sessionId, parentId, branch, title, "$v")
        VALUES ('sess-root', NULL, 'main', 'Root Session', 3),
               ('sess-branch-1', 'sess-root', 'feature/import', 'Branch Session 1', 3);
        INSERT OR REPLACE INTO chord_outbox (seq, format, next_id, writes) VALUES (1, 1, 10, '[]');
        UPDATE chord_meta SET last_seq = 5, next_id = 20, outbox = 1, outbox_floor = 1 WHERE singleton = 1;
        "#,
    )?;
    Ok(())
}

fn seed_common_files(root: &Path) -> Result<(), FixtureError> {
    fs::create_dir_all(root.join("backup/target-radius"))?;
    fs::write(
        root.join("backup/target-radius/head"),
        "old-upload-head-123
",
    )?;
    fs::write(root.join("backup/pause.json"), r#"{"paused":false}"#)?;
    fs::create_dir_all(root.join("cache"))?;
    fs::write(root.join("cache/warm.bin"), b"cached-bytes")?;
    fs::write(
        root.join("config.json"),
        format!(r#"{{"buildPin":"{PRE_RESET_BUILD_PIN}","listen":{{"host":"127.0.0.1","port":0}}}}"#),
    )?;
    Ok(())
}

fn seed_worker_store(root: &Path, session_id: &str, schema_version: u32) -> Result<PathBuf, FixtureError> {
    let worker_db = root.join("workers").join(session_id).join("store.sqlite");
    let conn = init_base_store(&worker_db, schema_version)?;
    conn.execute(
        "INSERT OR REPLACE INTO chord_tables (name, definition) VALUES (?1, ?2)",
        params![
            "pi.sessions.store:pi.sessions.branch_history",
            r#"{"origin":"ultron-roam","version":2,"fingerprint":"fp_branch_hist_v2","columns":{"turnId":{"type":"text"},"branch":{"type":"text"},"parentTurnId":{"type":"text"}},"key":["turnId"],"indexes":{}}"#,
        ],
    )?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS "pi.sessions.store:pi.sessions.branch_history" (
            turnId TEXT PRIMARY KEY,
            branch TEXT NOT NULL,
            parentTurnId TEXT,
            "$v" INTEGER NOT NULL DEFAULT 2
        );
        INSERT OR REPLACE INTO "pi.sessions.store:pi.sessions.branch_history" (turnId, branch, parentTurnId, "$v")
        VALUES ('turn-1', 'main', NULL, 2), ('turn-2', 'feature/import', 'turn-1', 2);
        INSERT OR REPLACE INTO chord_outbox (seq, format, next_id, writes) VALUES (1, 1, 5, '[]');
        "#,
    )?;
    fs::create_dir_all(root.join("workers").join(session_id).join("backup/target-radius"))?;
    fs::write(
        root.join("workers").join(session_id).join("backup/target-radius/head"),
        "worker-upload-head
",
    )?;
    Ok(worker_db)
}

/// Builds a supported pre-reset (`4b44326bab`) fixture directory.
pub fn build_supported_pre_reset_fixture(root: &Path) -> Result<FixtureBuildResult, FixtureError> {
    fs::create_dir_all(root)?;
    let server_store = root.join("server/store.sqlite");
    let conn = init_base_store(&server_store, PRE_RESET_STORE_SCHEMA)?;
    seed_pre_reset_core_tables(&conn)?;
    seed_common_files(root)?;
    let worker_store = seed_worker_store(root, "sess-root", PRE_RESET_STORE_SCHEMA)?;
    Ok(FixtureBuildResult {
        root: root.to_path_buf(),
        server_store,
        worker_stores: vec![worker_store],
        expected_sessions: vec!["sess-root".to_owned(), "sess-branch-1".to_owned()],
        expected_branches: vec!["main".to_owned(), "feature/import".to_owned()],
    })
}

/// Builds a supported pre-reset fixture with older legacy document, preference, summary, and provider versions.
pub fn build_supported_older_versioned_fixture(root: &Path) -> Result<FixtureBuildResult, FixtureError> {
    let result = build_supported_pre_reset_fixture(root)?;
    let conn = Connection::open(&result.server_store)?;
    conn.execute(
        "INSERT OR REPLACE INTO chord_tables (name, definition) VALUES (?1, ?2)",
        params![
            "pi.providers.model-providers:pi.providers.model-providers",
            r#"{"origin":"ultron-roam","version":3,"fingerprint":"fp_model_providers_v3","columns":{"provider":{"type":"text"},"keyFrom":{"type":"text"},"token":{"type":"text"}},"key":["provider"],"indexes":{}}"#,
        ],
    )?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS "pi.providers.model-providers:pi.providers.model-providers" (
            provider TEXT PRIMARY KEY,
            keyFrom TEXT NOT NULL,
            token TEXT NOT NULL,
            "$v" INTEGER NOT NULL DEFAULT 3
        );
        INSERT OR REPLACE INTO "pi.providers.model-providers:pi.providers.model-providers" (provider, keyFrom, token, "$v")
        VALUES ('empty-provider', 'secret', '', 3), ('live-provider', 'secret', 'enc:token-ok', 3);
        INSERT INTO chord_documents (id, owner, namespace, kind, key, history, created_at, retired_at, meta, revision, version, fingerprint, host)
        VALUES (10, 'pi.mcp', 'default', 'pi.mcp.servers', 'srv-1', 'latest', 1000, NULL, NULL, 1, 1, 'fp_mcp_v1', NULL),
               (11, 'pi.sessions', 'default', 'pi.sessions.session', 'sess-root', 'latest', 1001, NULL, NULL, 1, 1, 'fp_sess_sum_v1', NULL),
               (12, 'pi.harness', 'default', 'pi.harness.switches', 'default', 'latest', 1002, NULL, NULL, 1, 1, 'fp_harness_v1', NULL);
        INSERT INTO chord_revisions (document_id, seq, kind, version, content)
        VALUES (10, 1, 'base', 1, '{"transport":{"kind":"stdio","command":"mcp-bin"},"secret":"enc:mcp-tok"}'),
               (11, 1, 'base', 1, '{"title":"Root Session","branch":"main"}'),
               (12, 1, 'base', 1, '{"value":["ask_role","shell"]}');
        "#,
    )?;
    Ok(result)
}

/// Builds an already-migrated v1 pin fixture (Chord store schema v4).
pub fn build_latest_v1_pin_fixture(root: &Path) -> Result<FixtureBuildResult, FixtureError> {
    fs::create_dir_all(root)?;
    let server_store = root.join("server/store.sqlite");
    let conn = init_base_store(&server_store, RESET_STORE_SCHEMA)?;
    conn.execute(
        "INSERT OR REPLACE INTO chord_tables (name, definition) VALUES (?1, ?2)",
        params![
            "pi.sessions.store:pi.sessions.graph",
            r#"{"origin":"ultron-roam","version":1,"fingerprint":"fp_sessions_graph_v1","columns":{"sessionId":{"type":"text"},"parentId":{"type":"text"},"branch":{"type":"text"},"title":{"type":"text"}},"key":["sessionId"],"indexes":{}}"#,
        ],
    )?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS "pi.sessions.store:pi.sessions.graph" (
            sessionId TEXT PRIMARY KEY,
            parentId TEXT,
            branch TEXT NOT NULL,
            title TEXT NOT NULL,
            "$v" INTEGER NOT NULL DEFAULT 1
        );
        INSERT OR REPLACE INTO "pi.sessions.store:pi.sessions.graph" (sessionId, parentId, branch, title, "$v")
        VALUES ('sess-v1', NULL, 'main', 'V1 Session', 1);
        "#,
    )?;
    Ok(FixtureBuildResult {
        root: root.to_path_buf(),
        server_store,
        worker_stores: Vec::new(),
        expected_sessions: vec!["sess-v1".to_owned()],
        expected_branches: vec!["main".to_owned()],
    })
}

/// Builds a behind-pre-reset fixture (older table fingerprint behind commit `4b44326bab`).
pub fn build_behind_pre_reset_fixture(root: &Path) -> Result<FixtureBuildResult, FixtureError> {
    fs::create_dir_all(root)?;
    let server_store = root.join("server/store.sqlite");
    let conn = init_base_store(&server_store, PRE_RESET_STORE_SCHEMA)?;
    conn.execute(
        "INSERT OR REPLACE INTO chord_tables (name, definition) VALUES (?1, ?2)",
        params![
            "pi.things.store:pi.things.things",
            r#"{"origin":"ultron-roam","version":2,"fingerprint":"fp_things_older_v2","columns":{"id":{"type":"text"}},"key":["id"],"indexes":{}}"#,
        ],
    )?;
    Ok(FixtureBuildResult {
        root: root.to_path_buf(),
        server_store,
        worker_stores: Vec::new(),
        expected_sessions: Vec::new(),
        expected_branches: Vec::new(),
    })
}

/// Builds an unknown/future schema fixture (schema version 99 and unrecognized `pi.*` table).
pub fn build_unknown_future_schema_fixture(root: &Path) -> Result<FixtureBuildResult, FixtureError> {
    fs::create_dir_all(root)?;
    let server_store = root.join("server/store.sqlite");
    let conn = init_base_store(&server_store, 99)?;
    conn.execute(
        "INSERT OR REPLACE INTO chord_tables (name, definition) VALUES (?1, ?2)",
        params![
            "pi.future.store:pi.future.quantum_state",
            r#"{"origin":"ultron-roam","version":9,"fingerprint":"fp_future_v9","columns":{"id":{"type":"text"}},"key":["id"],"indexes":{}}"#,
        ],
    )?;
    Ok(FixtureBuildResult {
        root: root.to_path_buf(),
        server_store,
        worker_stores: Vec::new(),
        expected_sessions: Vec::new(),
        expected_branches: Vec::new(),
    })
}

/// Builds a pre-reset fixture with colliding IDs between `pi.things.secrets` and `pi.things.pending-secrets`.
pub fn build_id_collision_fixture(root: &Path) -> Result<FixtureBuildResult, FixtureError> {
    let result = build_supported_pre_reset_fixture(root)?;
    let conn = Connection::open(&result.server_store)?;
    conn.execute(
        r#"INSERT OR REPLACE INTO "pi.things.store:pi.things.pending-secrets" (id, owner, label, locked, payload, "$v")
           VALUES ('sec-1', 'owner-bob', 'colliding-pending-key', 0, 'enc:v1:opaque-collision', 2)"#,
        [],
    )?;
    Ok(result)
}

/// Builds a pre-reset fixture containing locked secrets and raw secret sentinels to test redaction.
pub fn build_locked_secret_fixture(root: &Path) -> Result<FixtureBuildResult, FixtureError> {
    let result = build_supported_pre_reset_fixture(root)?;
    let conn = Connection::open(&result.server_store)?;
    conn.execute(
        r#"INSERT OR REPLACE INTO "pi.things.store:pi.things.secrets" (id, owner, label, locked, payload, "$v")
           VALUES ('sec-locked-1', 'owner-alice', ?1, 1, ?2, 3)"#,
        params![
            format!("vault-locked token={LOCKED_TOKEN_SENTINEL}"),
            LOCKED_SECRET_SENTINEL,
        ],
    )?;
    Ok(result)
}

/// Builds a pre-reset fixture containing an undeclared built-in plugin schema.
pub fn build_missing_plugin_schema_fixture(root: &Path) -> Result<FixtureBuildResult, FixtureError> {
    let result = build_supported_pre_reset_fixture(root)?;
    let conn = Connection::open(&result.server_store)?;
    conn.execute(
        "INSERT OR REPLACE INTO chord_tables (name, definition) VALUES (?1, ?2)",
        params![
            "pi.unregistered-plugin.store:pi.unregistered-plugin.items",
            r#"{"origin":"ultron-roam","version":2,"fingerprint":"fp_unregistered_v2","columns":{"id":{"type":"text"}},"key":["id"],"indexes":{}}"#,
        ],
    )?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS "pi.unregistered-plugin.store:pi.unregistered-plugin.items" (
            id TEXT PRIMARY KEY
        );
        INSERT OR REPLACE INTO "pi.unregistered-plugin.store:pi.unregistered-plugin.items" (id) VALUES ('item-1');
        "#,
    )?;
    Ok(result)
}

/// Builds a pre-reset fixture with user plugin tables, documents, and files that must be preserved untouched.
pub fn build_user_plugin_preserved_fixture(root: &Path) -> Result<FixtureBuildResult, FixtureError> {
    let result = build_supported_pre_reset_fixture(root)?;
    let conn = Connection::open(&result.server_store)?;
    conn.execute(
        "INSERT OR REPLACE INTO chord_tables (name, definition) VALUES (?1, ?2)",
        params![
            "acme.custom-plugin.store:acme.custom-plugin.records",
            r#"{"origin":"user","version":7,"fingerprint":"fp_user_v7","columns":{"id":{"type":"text"},"val":{"type":"text"}},"key":["id"],"indexes":{}}"#,
        ],
    )?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS "acme.custom-plugin.store:acme.custom-plugin.records" (
            id TEXT PRIMARY KEY,
            val TEXT NOT NULL,
            "$v" INTEGER NOT NULL DEFAULT 7
        );
        INSERT OR REPLACE INTO "acme.custom-plugin.store:acme.custom-plugin.records" (id, val, "$v")
        VALUES ('u-1', 'keep-me-intact', 7);
        INSERT INTO chord_documents (id, owner, namespace, kind, key, history, created_at, retired_at, meta, revision, version, fingerprint, host)
        VALUES (99, 'acme.custom-plugin', 'user', 'acme.custom.doc', 'k1', 'latest', 2000, NULL, NULL, 1, 7, 'fp_user_doc_v7', NULL);
        INSERT INTO chord_revisions (document_id, seq, kind, version, content)
        VALUES (99, 1, 'base', 7, '{"custom":true}');
        "#,
    )?;
    fs::create_dir_all(root.join("plugins/acme.custom-plugin"))?;
    fs::write(
        root.join("plugins/acme.custom-plugin/state.json"),
        r#"{"userOwned":true,"version":7}"#,
    )?;
    Ok(result)
}

/// Builds a corrupted SQLite fixture (invalid bytes in `server/store.sqlite`).
pub fn build_corrupted_sqlite_fixture(root: &Path) -> Result<FixtureBuildResult, FixtureError> {
    fs::create_dir_all(root.join("server"))?;
    let server_store = root.join("server/store.sqlite");
    fs::write(&server_store, b"not-a-valid-sqlite-database-header")?;
    Ok(FixtureBuildResult {
        root: root.to_path_buf(),
        server_store,
        worker_stores: Vec::new(),
        expected_sessions: Vec::new(),
        expected_branches: Vec::new(),
    })
}

/// Builds a pre-reset fixture alongside a stale incomplete `<root>.migrating` staging directory.
pub fn build_interrupted_staging_fixture(root: &Path) -> Result<FixtureBuildResult, FixtureError> {
    let result = build_supported_pre_reset_fixture(root)?;
    let mut staging_os = root.as_os_str().to_os_string();
    staging_os.push(".migrating");
    let staging = PathBuf::from(staging_os);
    fs::create_dir_all(staging.join("server"))?;
    fs::write(staging.join("server/partial.tmp"), b"interrupted-copy")?;
    Ok(result)
}

/// Builds a large-scale pre-reset fixture with `thing_count` things and `session_count` sessions.
pub fn build_large_scale_fixture(
    root: &Path,
    thing_count: usize,
    session_count: usize,
) -> Result<FixtureBuildResult, FixtureError> {
    let result = build_supported_pre_reset_fixture(root)?;
    let mut conn = Connection::open(&result.server_store)?;
    let tx = conn.transaction()?;
    insert_scale_things(&tx, thing_count)?;
    insert_scale_sessions(&tx, session_count)?;
    tx.commit()?;
    Ok(result)
}

fn insert_scale_things(tx: &rusqlite::Transaction<'_>, thing_count: usize) -> Result<(), FixtureError> {
    let mut stmt = tx.prepare(
        r#"INSERT OR REPLACE INTO "pi.things.store:pi.things.things" (id, kind, source, managedBy, "$v")
           VALUES (?1, 'pi.things.item', '{"kind":"provider","provider":"github","name":"synced-group"}', '{"kind":"provider","provider":"github","name":"synced-group"}', 4)"#,
    )?;
    for i in 0..thing_count {
        stmt.execute([format!("thing-scale-{i}")])?;
    }
    Ok(())
}

fn insert_scale_sessions(tx: &rusqlite::Transaction<'_>, session_count: usize) -> Result<(), FixtureError> {
    let mut stmt = tx.prepare(
        r#"INSERT OR REPLACE INTO "pi.sessions.store:pi.sessions.graph" (sessionId, parentId, branch, title, "$v")
           VALUES (?1, ?2, ?3, ?4, 3)"#,
    )?;
    for i in 0..session_count {
        let parent = (i > 0).then(|| format!("sess-scale-{}", i / 2));
        stmt.execute(params![
            format!("sess-scale-{i}"),
            parent,
            format!("branch-{}", i % 16),
            format!("Session {i}"),
        ])?;
    }
    Ok(())
}
