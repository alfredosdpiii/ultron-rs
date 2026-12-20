//! End-to-end knowledge graph tests: SQL migration similarity, review notes, schema upgrades,
//! and rule credit ranking between the Rust writer and the Python reader (`knowledge_api.py`).

use std::path::Path;

use knowledge::{Note, SCHEMA_VERSION, Store, index_tree};
use ultron_sqlite::{Connection, Value};

use crate::common::{TempDir, git, kernel_json, kernel_python, parse_json, write_file};

const REPO: &str = "github.com/example/saas";
const NEW: &str =
    "backend/prisma/migrations/20261014120000_add_question_topic_list_version/migration.sql";
const AUDIT: &str =
    "backend/prisma/migrations/20260808000000_add_ki_audit_event/migration.sql";

const AUDIT_SQL: &str = r#"
CREATE TABLE "ki_audit_event" (
    "id" UUID NOT NULL,
    "organization_id" UUID NOT NULL REFERENCES "organizations" ("id"),
    "action" TEXT NOT NULL,
    "created_at" TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT "ki_audit_event_pkey" PRIMARY KEY ("id")
);
CREATE INDEX "ki_audit_event_org_idx" ON "ki_audit_event" ("organization_id");

CREATE OR REPLACE FUNCTION "ki_audit_event_no_update"() RETURNS TRIGGER AS $$
BEGIN
    RAISE EXCEPTION 'ki_audit_event is append-only: UPDATE is not permitted';
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER "ki_audit_event_no_update_trg"
    BEFORE UPDATE ON "ki_audit_event"
    FOR EACH ROW
    EXECUTE FUNCTION "ki_audit_event_no_update"();

CREATE OR REPLACE FUNCTION "ki_audit_event_retention_guard"() RETURNS TRIGGER AS $$
BEGIN
    IF OLD."created_at" > now() - interval '1 year' THEN
        RAISE EXCEPTION 'ki_audit_event row % is inside retention', OLD."id";
    END IF;
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER "ki_audit_event_retention_trg"
    BEFORE DELETE ON "ki_audit_event"
    FOR EACH ROW
    EXECUTE FUNCTION "ki_audit_event_retention_guard"();

CREATE OR REPLACE FUNCTION "ki_audit_event_no_truncate"() RETURNS TRIGGER AS $$
BEGIN
    RAISE EXCEPTION 'ki_audit_event is append-only: TRUNCATE is not permitted';
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER "ki_audit_event_no_truncate_trg"
    BEFORE TRUNCATE ON "ki_audit_event"
    FOR EACH STATEMENT
    EXECUTE FUNCTION "ki_audit_event_no_truncate"();
"#;

const NEW_SQL: &str = r#"
CREATE TABLE "question_topic_list_version" (
  "id" SERIAL PRIMARY KEY,
  "organization_id" UUID NOT NULL,
  "topics" JSONB NOT NULL,
  CONSTRAINT "question_topic_list_version_org_fkey" FOREIGN KEY ("organization_id")
      REFERENCES "organizations" ("id") ON DELETE CASCADE ON UPDATE CASCADE
);

-- Append-only. UPDATE is refused; DELETE is left to the organization cascade.
CREATE OR REPLACE FUNCTION topic_version_refuse_update()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  RAISE EXCEPTION 'question_topic_list_version is append-only';
END $$;
DROP TRIGGER IF EXISTS "question_topic_list_version_no_update" ON "question_topic_list_version";
CREATE TRIGGER "question_topic_list_version_no_update"
  BEFORE UPDATE ON "question_topic_list_version"
  FOR EACH STATEMENT EXECUTE FUNCTION topic_version_refuse_update();
"#;

const AUDIT_SVC: &str = concat!(
    "import { Injectable } from '@nestjs/common';\n",
    "@Injectable()\n",
    "export class AuditService {\n",
    "  record() { return this.prisma.kiAuditEvent.create({}); }\n",
    "}\n",
);

const TOPICS_SVC: &str = concat!(
    "import { Injectable } from '@nestjs/common';\n",
    "@Injectable()\n",
    "export class QuestionTopicsService {\n",
    "  save() { return this.prisma.questionTopicListVersion.create({}); }\n",
    "}\n",
);

fn ordinary_migration_sql(table: &str) -> String {
    format!(
        concat!(
            "CREATE TABLE \"{table}\" (\"id\" UUID NOT NULL, ",
            "\"organization_id\" UUID REFERENCES \"organizations\" (\"id\") ON DELETE CASCADE);\n",
            "CREATE INDEX \"{table}_org_idx\" ON \"{table}\" (\"organization_id\");\n",
        ),
        table = table,
    )
}

fn repository(root: &Path) -> (String, String) {
    git(root, &["init", "-q", "-b", "main"]);
    let ordinary = [
        ("20250404191022_add_knowledge_interaction_models", "kis"),
        ("20250405125046_add_ki_chat_features", "chats"),
        ("20250407104145_add_related_images", "images"),
        ("20250429075336_update_user_for_cognito", "users"),
        ("20250430080016_add_organization_enums_and_relations", "organizations"),
        ("20250501000000_add_feedback", "feedback"),
    ];
    for (name, table) in ordinary {
        let rel_path = format!("backend/prisma/migrations/{name}/migration.sql");
        write_file(root, &rel_path, &ordinary_migration_sql(table));
    }

    let rls_sql = concat!(
        "ALTER TABLE \"kis\" ENABLE ROW LEVEL SECURITY;\n",
        "CREATE POLICY tenant_isolation ON \"kis\" USING (true);\n",
    );
    write_file(
        root,
        "backend/prisma/migrations/20260601000000_add_tenant_rls/migration.sql",
        rls_sql,
    );
    write_file(root, AUDIT, AUDIT_SQL);
    write_file(root, "backend/src/audit/audit.service.ts", AUDIT_SVC);

    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base"]);
    let base = git(root, &["rev-parse", "HEAD"]);

    write_file(root, NEW, NEW_SQL);
    write_file(root, "backend/src/topics/question-topics.service.ts", TOPICS_SVC);
    git(root, &["add", "-A"]);
    git(
        root,
        &["commit", "-q", "-m", "Store question topic lists as append-only versions"],
    );
    let head = git(root, &["rev-parse", "HEAD"]);
    (base, head)
}

fn sql(db: &Path) -> Connection {
    Connection::open(db).unwrap()
}

fn stored_schema(db: &Path) -> i64 {
    sql(db)
        .query_row("SELECT value FROM meta WHERE key = 'schema_version'", &[], |row| {
            row.get::<String>(0)
        })
        .unwrap()
        .unwrap()
        .parse()
        .unwrap()
}

fn construct_kinds(db: &Path, rev: &str, path: &str) -> Vec<String> {
    const QUERY: &str = concat!(
        "SELECT c.kind FROM constructs c JOIN entries e ON e.blob = c.blob ",
        "JOIN trees t ON t.id = e.tree JOIN repos r ON r.id = t.repo ",
        "WHERE r.name = ?1 AND t.rev = ?2 AND e.path = ?3",
    );
    let conn = sql(db);
    let statement = conn.prepare(QUERY).unwrap();
    let params = [Value::from(REPO), Value::from(rev), Value::from(path)];
    let mut kinds = Vec::new();
    for row in statement.query(&params).unwrap() {
        kinds.push(row.unwrap().get::<String>(0).unwrap());
    }
    kinds
}

fn set_schema_version(db: &Path, version: i64) {
    let script = r#"
import sqlite3
conn = sqlite3.connect(sys.argv[1])
conn.execute(
    "UPDATE meta SET value = ? WHERE key = 'schema_version'",
    (sys.argv[2],),
)
conn.commit()
print('ok')
"#;
    let out = kernel_python(script, &[&db.display().to_string(), &version.to_string()]);
    assert_eq!(out, "ok");
}

fn note(pull: i64, path: &str, author: &str, body: &str, state: &str) -> Note {
    Note {
        pull,
        path: path.into(),
        line: Some(65),
        author: author.into(),
        body: body.into(),
        url: format!("https://github.com/example/saas/pull/{pull}#discussion-{author}"),
        at: format!("2026-08-{:02}T10:00:00Z", pull % 28 + 1),
        state: state.into(),
        human: true,
        missed: false,
    }
}

#[test]
fn indexes_migration_trigger_shape() {
    let dir = TempDir::new("knowledge-similar");
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let (_, head) = repository(&root);

    let db = dir.path().join("knowledge/graph.db");
    let stats = index_tree(&db, REPO, &root, "HEAD").unwrap();
    assert_eq!(stats.rev, head);
    assert_eq!(stats.files, 11, "{stats:?}");

    let kinds = construct_kinds(&db, &head, NEW);
    for kind in [
        "sql:create-table",
        "sql:foreign-key",
        "sql:on-delete-cascade",
        "sql:raise-exception",
        "sql:trigger:before-update",
        "sql:trigger:for-each-statement",
    ] {
        assert!(kinds.iter().any(|item| item == kind), "{kind} missing from {kinds:?}");
    }
    assert!(
        !kinds.iter().any(|kind| kind == "sql:trigger:before-truncate"),
        "{kinds:?}"
    );
    let audit = construct_kinds(&db, &head, AUDIT);
    assert!(audit.iter().any(|item| item == "sql:trigger:before-truncate"), "{audit:?}");
}

#[test]
fn later_revision_reads_only_new_blobs() {
    let dir = TempDir::new("knowledge-similar");
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let (base, head) = repository(&root);
    let db = dir.path().join("graph.db");

    let first = index_tree(&db, REPO, &root, &base).unwrap();
    assert_eq!(first.read, 9, "{first:?}");
    let second = index_tree(&db, REPO, &root, &head).unwrap();
    assert_eq!(second.read, 2, "{second:?}");
    let again = index_tree(&db, REPO, &root, &head).unwrap();
    assert_eq!(again.read, 0, "{again:?}");

    let store = Store::open(&db).unwrap();
    assert_eq!(store.tree_count(REPO).unwrap(), 2);
    assert!(construct_kinds(&db, &base, NEW).is_empty());
    assert!(!construct_kinds(&db, &head, NEW).is_empty());
}

#[test]
fn newer_schema_is_refused_not_rewritten() {
    let dir = TempDir::new("knowledge-similar");
    let db = dir.path().join("graph.db");
    drop(Store::open(&db).unwrap());

    set_schema_version(&db, SCHEMA_VERSION + 1);
    let error = Store::open(&db).err().expect("a newer schema is refused");
    assert!(error.0.contains("newer"), "{error}");
}

#[test]
fn kernel_ranks_audit_migration_first() {
    let dir = TempDir::new("knowledge-similar");
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let (_, head) = repository(&root);

    let db = dir.path().join("graph.db");
    index_tree(&db, REPO, &root, "HEAD").unwrap();

    let script = r#"
from knowledge_api import Knowledge
k = Knowledge.open(sys.argv[1], sys.argv[2], sys.argv[3])
print(json.dumps([[s.path, s.shared] for s in k.similar(sys.argv[4])]))
"#;
    let ranked = kernel_json(script, &[&db.display().to_string(), REPO, &head, NEW]);
    let items = ranked.as_array().unwrap();
    assert!(!items.is_empty(), "{ranked}");
    assert_eq!(items[0].get_index(0).unwrap().as_str(), Some(AUDIT), "{ranked}");

    let shared = items[0].get_index(1).unwrap().as_array().unwrap();
    assert!(
        shared.iter().any(|v| v.as_str() == Some("sql:trigger:before-update")),
        "{ranked}"
    );
    for item in &items[1..] {
        assert_ne!(item.get_index(0).unwrap().as_str(), Some(NEW));
    }
}

#[test]
fn kernel_returns_none_for_unknown_store() {
    let dir = TempDir::new("knowledge-similar");
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let (_, head) = repository(&root);

    let db = dir.path().join("graph.db");
    index_tree(&db, REPO, &root, "HEAD").unwrap();

    let script = r#"
from knowledge_api import Knowledge
db, repo, head = sys.argv[1:4]
print(json.dumps([
    Knowledge.open(db + '.missing', repo, head) is None,
    Knowledge.open(db, 'github.com/other/repo', head) is None,
    Knowledge.open(db, repo, '0' * 40) is None,
    Knowledge.open(None, repo, head) is None,
]))
"#;
    let out = kernel_python(script, &[&db.display().to_string(), REPO, &head]);
    assert_eq!(out, "[true, true, true, true]");

    set_schema_version(&db, SCHEMA_VERSION + 1);
    let check_script = r#"
from knowledge_api import Knowledge
print(Knowledge.open(sys.argv[1], sys.argv[2], sys.argv[3]) is None)
"#;
    let out = kernel_python(check_script, &[&db.display().to_string(), REPO, &head]);
    assert_eq!(out, "True", "another schema version is no knowledge");
}

#[test]
fn brief_names_similar_audit_migration() {
    let dir = TempDir::new("knowledge-similar");
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let (base, head) = repository(&root);

    let db = dir.path().join("graph.db");
    index_tree(&db, REPO, &root, &head).unwrap();

    let body = r#"
import autoreview_deep as deep
import review_api as r
from knowledge_api import Knowledge
root, base, head, db, repo = sys.argv[1:6]
files = r.parse_diff(r.Git(root).out('diff', '-U3', base, head, '--'))
reader = r._rev_reader(r.Git(root), head)
without = deep.build_brief(deep.Repo(root, head), files, reader, base=base).text
k = Knowledge.open(db, repo, head)
with_k = deep.build_brief(
    deep.Repo(root, head), files, reader, base=base, knowledge=k
).text
small = deep.build_brief(
    deep.Repo(root, head), files, reader, base=base, knowledge=k, limit=900
).text
print(json.dumps({'without': without, 'with': with_k, 'small': small}))
"#;
    let briefs = kernel_json(
        body,
        &[
            &root.display().to_string(),
            &base,
            &head,
            &db.display().to_string(),
            REPO,
        ],
    );

    let without = briefs.get("without").unwrap().as_str().unwrap();
    let with = briefs.get("with").unwrap().as_str().unwrap();
    assert!(without.contains("same name elsewhere"), "{without}");
    assert!(
        without.contains("20250404191022_add_knowledge_interaction_models"),
        "{without}"
    );
    assert!(!without.contains("add_ki_audit_event"), "{without}");

    let like = with
        .lines()
        .find(|line| line.starts_with(&format!("Like {NEW}")))
        .unwrap_or_else(|| panic!("no Like line for the new migration in:\n{with}"));
    assert!(like.contains(AUDIT), "{like}");
    assert!(like.contains("trigger before-update"), "{like}");
    assert!(!with.contains("same name elsewhere"), "{with}");

    let small = briefs.get("small").unwrap().as_str().unwrap();
    assert!(small.ends_with("(brief cut at its size limit)"), "{small}");
    assert!(small.contains(&format!("Like {NEW}")), "{small}");
}

#[test]
fn schema_1_store_gains_notes_table() {
    let dir = TempDir::new("knowledge-similar");
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let (_, head) = repository(&root);

    let db = dir.path().join("graph.db");
    index_tree(&db, REPO, &root, "HEAD").unwrap();

    let downgrade = r#"
import sqlite3
conn = sqlite3.connect(sys.argv[1])
conn.execute('DROP TABLE notes')
conn.execute("UPDATE meta SET value = '1' WHERE key = 'schema_version'")
conn.commit()
print('ok')
"#;
    assert_eq!(kernel_python(downgrade, &[&db.display().to_string()]), "ok");

    let mut store = Store::open(&db).unwrap();
    assert_eq!(stored_schema(&db), SCHEMA_VERSION);
    assert_eq!(store.tree_count(REPO).unwrap(), 1);
    assert!(!construct_kinds(&db, &head, NEW).is_empty());
    assert_eq!(
        store
            .record_notes(REPO, &[note(2801, AUDIT, "jgericardo", "TRUNCATE?", "open")])
            .unwrap(),
        1
    );
}

#[test]
fn note_updates_state_and_host_meta() {
    let dir = TempDir::new("knowledge-similar");
    let db = dir.path().join("graph.db");
    let mut store = Store::open(&db).unwrap();

    let first = note(
        2801,
        AUDIT,
        "samsamlopez",
        "TRUNCATE skips the row-level DELETE trigger.",
        "open",
    );
    assert_eq!(store.record_notes(REPO, std::slice::from_ref(&first)).unwrap(), 1);

    let addressed = Note {
        state: "addressed".into(),
        ..first.clone()
    };
    assert_eq!(store.record_notes(REPO, &[addressed]).unwrap(), 0);
    assert_eq!(
        sql(&db)
            .query_row("SELECT COUNT(*) FROM notes", &[], |row| row.get::<i64>(0))
            .unwrap(),
        Some(1)
    );

    let read_state = r#"
import sqlite3
row = sqlite3.connect(sys.argv[1]).execute('SELECT state FROM notes').fetchone()
print(row[0])
"#;
    assert_eq!(kernel_python(read_state, &[&db.display().to_string()]), "addressed");

    assert_eq!(store.meta("notes_backfilled:x").unwrap(), None);
    store
        .set_meta("notes_backfilled:x", "2026-10-21T00:00:00.000Z")
        .unwrap();
    assert_eq!(
        store.meta("notes_backfilled:x").unwrap().as_deref(),
        Some("2026-10-21T00:00:00.000Z")
    );
    assert!(store.set_meta("schema_version", "9").is_err());
    assert_eq!(stored_schema(&db), SCHEMA_VERSION);
}

#[test]
fn investigator_gets_similar_notes() {
    let dir = TempDir::new("knowledge-similar");
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let (_, head) = repository(&root);

    let db = dir.path().join("graph.db");
    index_tree(&db, REPO, &root, "HEAD").unwrap();

    let feedback_migration =
        "backend/prisma/migrations/20250501000000_add_feedback/migration.sql";
    let seed_notes = [
        note(
            2801,
            AUDIT,
            "samsamlopez",
            "TRUNCATE skips the row-level DELETE trigger; add a statement-level one.",
            "addressed",
        ),
        note(
            2801,
            AUDIT,
            "julesballaran",
            "Name the retention window in the comment.",
            "open",
        ),
        note(
            2790,
            feedback_migration,
            "jplbnrs",
            "Index the organization column.",
            "addressed",
        ),
    ];
    let mut store = Store::open(&db).unwrap();
    store.record_notes(REPO, &seed_notes).unwrap();
    drop(store);

    let body = r#"
import autoreview_deep as deep
root, head, db, repo, new, audit = sys.argv[1:7]
r = deep.Repo(root, head)
r.knowledge = {'db': db, 'repo': repo, 'rev': head}
out = {}
for kind, path in (('like_notes', new), ('review_notes', audit), ('review_notes', new)):
    title, body = deep.serve_request(r, {kind: {'path': path}})
    out[kind + ':' + path] = [title, body]

bare = deep.Repo(root, head)
try:
    deep.serve_request(bare, {'like_notes': {'path': new}})
    out['bare'] = 'served'
except deep.Rejected as error:
    out['bare'] = str(error)
print(json.dumps(out))
"#;
    let served = kernel_json(
        body,
        &[
            &root.display().to_string(),
            &head,
            &db.display().to_string(),
            REPO,
            NEW,
            AUDIT,
        ],
    );

    let like = served
        .get(&format!("like_notes:{NEW}"))
        .and_then(|v| v.get_index(1))
        .and_then(|v| v.as_str())
        .unwrap();
    assert!(like.contains("#2801 samsamlopez on"), "{like}");
    assert!(like.contains("TRUNCATE skips the row-level DELETE trigger"), "{like}");
    assert!(like.contains("trigger before-update"), "{like}");
    assert!(!like.contains("retention window"), "{like}");
    assert!(!like.contains("Index the organization column"), "{like}");

    let own = served
        .get(&format!("review_notes:{AUDIT}"))
        .and_then(|v| v.get_index(1))
        .and_then(|v| v.as_str())
        .unwrap();
    let addressed_pos = own.find("samsamlopez").unwrap();
    let open_pos = own.find("julesballaran").unwrap();
    assert!(addressed_pos < open_pos, "{own}");
    assert!(own.contains("[open, 2026-08-"), "{own}");

    let empty = served
        .get(&format!("review_notes:{NEW}"))
        .and_then(|v| v.get_index(1))
        .and_then(|v| v.as_str());
    assert_eq!(empty, Some("no earlier review comment on this file"));
    assert_eq!(
        served.get("bare").and_then(|v| v.as_str()),
        Some("no review history is available for this repository")
    );
}

#[test]
fn schema_2_store_gains_rule_columns() {
    let dir = TempDir::new("knowledge-similar");
    let db = dir.path().join("graph.db");

    let mut store = Store::open(&db).unwrap();
    store
        .record_notes(REPO, &[note(2801, AUDIT, "samsamlopez", "TRUNCATE?", "addressed")])
        .unwrap();
    store
        .set_meta("notes_backfilled:x", "2026-10-21T00:00:00.000Z")
        .unwrap();
    drop(store);

    let downgrade = r#"
import sqlite3
conn = sqlite3.connect(sys.argv[1])
conn.executescript('''
ALTER TABLE notes RENAME TO old;
CREATE TABLE notes (
    id INTEGER PRIMARY KEY, repo INTEGER NOT NULL, pull INTEGER NOT NULL,
    path TEXT NOT NULL, line INTEGER, author TEXT NOT NULL, body TEXT NOT NULL,
    url TEXT NOT NULL, at TEXT NOT NULL, state TEXT NOT NULL,
    UNIQUE (repo, url)
);
INSERT INTO notes
    SELECT id, repo, pull, path, line, author, body, url, at, state FROM old;
DROP TABLE old;
UPDATE meta SET value = '2' WHERE key = 'schema_version';
''')
conn.commit()
print('ok')
"#;
    assert_eq!(kernel_python(downgrade, &[&db.display().to_string()]), "ok");

    let mut store = Store::open(&db).unwrap();
    assert_eq!(stored_schema(&db), SCHEMA_VERSION);
    assert_eq!(store.meta("notes_backfilled:x").unwrap(), None);

    let read_state = r#"
import sqlite3
row = sqlite3.connect(sys.argv[1]).execute('SELECT state FROM notes').fetchone()
print(row[0])
"#;
    assert_eq!(kernel_python(read_state, &[&db.display().to_string()]), "outdated");

    let url = note(2801, AUDIT, "samsamlopez", "", "").url;
    let id = store.note_id(REPO, &url).unwrap().unwrap();
    assert_eq!(store.rule_credit(id).unwrap(), Some((0, 0, false, true)));
    assert_eq!(
        store.credit_rules(REPO, &[(id, true), (id, false), (id, true)]).unwrap(),
        3
    );
    assert_eq!(store.credit_rules("github.com/other/repo", &[(id, true)]).unwrap(), 0);
    assert_eq!(store.rule_credit(id).unwrap(), Some((2, 1, false, true)));

    let missed = Note {
        missed: true,
        ..note(2801, AUDIT, "samsamlopez", "TRUNCATE?", "addressed")
    };
    store.record_notes(REPO, &[missed]).unwrap();
    store
        .record_notes(REPO, &[note(2801, AUDIT, "samsamlopez", "TRUNCATE?", "addressed")])
        .unwrap();
    assert_eq!(store.rule_credit(id).unwrap(), Some((2, 1, true, true)));
    assert_eq!(store.mark_not_human(REPO, &["SamSamLopez".into()]).unwrap(), 1);
    assert_eq!(store.rule_credit(id).unwrap(), Some((2, 1, true, false)));
}

#[test]
fn rules_rank_by_credit_and_filter_cited() {
    let dir = TempDir::new("knowledge-similar");
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let (_, head) = repository(&root);

    let db = dir.path().join("graph.db");
    index_tree(&db, REPO, &root, "HEAD").unwrap();

    let mut store = Store::open(&db).unwrap();
    let truncate = Note {
        missed: true,
        ..note(
            2801,
            AUDIT,
            "samsamlopez",
            "TRUNCATE skips the row-level DELETE trigger.",
            "addressed",
        )
    };
    let window = note(2802, AUDIT, "julesballaran", "Name the retention window.", "addressed");
    let bot = Note {
        human: false,
        ..note(2803, AUDIT, "coderabbitai", "Consider an index.", "addressed")
    };
    let open = note(2804, AUDIT, "jgericardo", "Why not a view?", "open");
    let wrong = note(2805, AUDIT, "jplbnrs", "Use a sequence.", "addressed");
    store
        .record_notes(REPO, &[truncate.clone(), window.clone(), bot, open, wrong.clone()])
        .unwrap();

    let id = |n: &Note| store.note_id(REPO, &n.url).unwrap().unwrap();
    let (truncate_id, window_id, wrong_id) = (id(&truncate), id(&window), id(&wrong));
    store
        .credit_rules(
            REPO,
            &[
                (window_id, true),
                (window_id, true),
                (wrong_id, false),
                (wrong_id, false),
                (wrong_id, false),
            ],
        )
        .unwrap();
    drop(store);

    let body = r#"
import autoreview_deep as deep
root, head, db, repo, new = sys.argv[1:6]
r = deep.Repo(root, head)
r.knowledge = {'db': db, 'repo': repo, 'rev': head}
title, served = deep.serve_request(r, {'rules_for': {'path': new}})
quote = r.lines(new)[1]
raw = {
    'file': new,
    'line': 2,
    'severity': 'high',
    'category': 'correctness',
    'claim': 'TRUNCATE is not refused',
    'why': 'w',
    'scenario': 'TRUNCATE question_topic_list_versions',
    'rules': ['R%d' % min(r.served_rules), 'R99999', 'x'],
    'evidence': [{'path': new, 'line': 2, 'quote': quote}],
}
finding, why = deep.normalize_deep(
    r, raw, 'claims', {new: set(range(1, 200))}, lambda level, c, s: level
)
out = {
    'title': title,
    'served': served,
    'ids': sorted(r.served_rules),
    'rules': finding['rules'] if finding is not None else None,
    'why': why,
}
print(json.dumps(out))
"#;
    let got = kernel_json(
        body,
        &[&root.display().to_string(), &head, &db.display().to_string(), REPO, NEW],
    );

    let served = got.get("served").unwrap().as_str().unwrap();
    let lines: Vec<&str> = served.lines().collect();
    assert_eq!(lines.len(), 2, "{served}");
    assert!(
        lines[0].starts_with(&format!(
            "R{truncate_id} #2801 samsamlopez on {AUDIT}:65 (like this file: "
        )),
        "{served}"
    );
    assert!(lines[0].contains("[this reviewer missed it on #2801]"), "{served}");
    assert!(lines[1].starts_with(&format!("R{window_id} #2802")), "{served}");
    assert!(
        lines[1].contains("[cited by 2 accepted and 0 rejected findings]"),
        "{served}"
    );
    assert_eq!(
        got.get("ids").unwrap(),
        &parse_json(&format!("[{truncate_id}, {window_id}]"))
    );
    assert_eq!(
        got.get("rules").unwrap(),
        &parse_json(&format!("[{truncate_id}]")),
        "{got}"
    );
}
