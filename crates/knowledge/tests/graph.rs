//! The graph a review queries: symbols with ranges and parents, calls by caller, and imports.
//! Indexed by the Rust writer and queried through the kernel's Python reader (`knowledge_api.py`)
//! and `autoreview_deep.py`.

use std::path::{Path, PathBuf};

use knowledge::{Store, index_tree};
use ultron_sqlite::Connection;

use crate::common::{TempDir, git, kernel_json, parse_json, write_file};

const REPO: &str = "github.com/example/saas";

const DB: &str = "\
export class DbService {
  runWithBypass(work) {
    return work(this.client);
  }
}
";

const TOPICS: &str = "\
import { Controller, Get, Post, UseGuards } from '@nestjs/common';
import { DbService } from '../db.service';
import { AdminGuard } from '../auth/admin.guard';

@Controller('topics')
export class TopicsController {
  constructor(private readonly db: DbService) {}

  @Get()
  list() {
    return this.db.runWithBypass((client) => client.topic.findMany());
  }

  @UseGuards(AdminGuard)
  @Post('purge')
  purge() {
    return this.db.runWithBypass((client) => client.topic.deleteMany());
  }
}
";

const AUDIT: &str = "\
import { DbService } from '../db.service';

export class AuditService {
  record(event) {
    return this.db.runWithBypass((client) => client.audit.create({ data: event }));
  }
}
";

const REPORTS: &str = "\
export class ReportsService {
  export() {
    return this.db.runWithBypass((client) => client.report.findMany());
  }
}
";

const ROUTES: &str = "\
from fastapi import APIRouter
from .store import Store

router = APIRouter()

@router.post('/modify')
def modify(request):
    return Store().save(request)
";

const STORE: &str = "\
class Store:
    def save(self, request):
        return self.session.add(request)
";

fn repository(root: &Path) -> (String, String) {
    git(root, &["init", "-q", "-b", "main"]);
    write_file(root, "backend/src/db.service.ts", DB);
    write_file(root, "backend/src/topics/topics.controller.ts", TOPICS);
    write_file(root, "backend/src/audit/audit.service.ts", AUDIT);
    write_file(root, "backend/src/auth/admin.guard.ts", "export class AdminGuard {}\n");
    write_file(root, "ml/app/routes.py", ROUTES);
    write_file(root, "ml/app/store.py", STORE);

    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base"]);
    let base = git(root, &["rev-parse", "HEAD"]);

    write_file(root, "backend/src/reports/reports.service.ts", REPORTS);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "Export reports"]);
    (base, git(root, &["rev-parse", "HEAD"]))
}

fn indexed() -> (TempDir, PathBuf, String, String) {
    let dir = TempDir::new("knowledge-graph");
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let (base, head) = repository(&root);

    let db = dir.path().join("knowledge/graph.db");
    index_tree(&db, REPO, &root, &base).unwrap();
    index_tree(&db, REPO, &root, &head).unwrap();
    (dir, db, base, head)
}

#[test]
fn graph_query_answers_at_revision() {
    let (_dir, db, base, head) = indexed();
    let body = r#"
from knowledge_api import Knowledge
db, repo, base, head = sys.argv[1:5]
out = {}
q_calls = (
    "SELECT path, caller, line FROM calls "
    "WHERE callee = 'runWithBypass' ORDER BY path, line"
)
for name, rev in (('base', base), ('head', head)):
    k = Knowledge.open(db, repo, rev)
    out[name] = k.query(q_calls)
    k.close()

k = Knowledge.open(db, repo, base)
q_methods = (
    "SELECT name, line, end_line FROM symbols "
    "WHERE kind = 'method' AND parent = 'TopicsController' ORDER BY line"
)
q_targets = (
    "SELECT path, name, target FROM imports "
    "WHERE module LIKE '.%' ORDER BY path, name"
)
q_guarded = (
    "SELECT DISTINCT c.path FROM calls c "
    "JOIN constructs k ON k.path = c.path "
    "WHERE c.callee = 'runWithBypass' AND k.kind = 'ts:decorator:UseGuards'"
)
out['methods'] = k.query(q_methods)
out['targets'] = k.query(q_targets)
out['guarded'] = k.query(q_guarded)
k.close()
print(json.dumps(out))
"#;
    let got = kernel_json(body, &[&db.display().to_string(), REPO, &base, &head]);

    let expected_callers = parse_json(
        r#"[
            ["path", "caller", "line"],
            [
                ["backend/src/audit/audit.service.ts", "record", 5],
                ["backend/src/topics/topics.controller.ts", "list", 11],
                ["backend/src/topics/topics.controller.ts", "purge", 17]
            ],
            false
        ]"#,
    );
    assert_eq!(got.get("base").unwrap(), &expected_callers);

    let head_rows = got.get("head").unwrap().get_index(1).unwrap();
    let head_list = head_rows.as_array().unwrap();
    assert_eq!(head_list.len(), 4, "{head_list:?}");
    assert_eq!(
        head_list[1],
        parse_json(r#"["backend/src/reports/reports.service.ts", "export", 3]"#)
    );

    let methods = got.get("methods").unwrap().get_index(1).unwrap();
    assert_eq!(
        methods,
        &parse_json(r#"[["constructor", 7, 7], ["list", 10, 12], ["purge", 16, 18]]"#)
    );

    let expected_targets = parse_json(
        r#"[
            ["backend/src/audit/audit.service.ts", "DbService", "backend/src/db.service.ts"],
            [
                "backend/src/topics/topics.controller.ts",
                "AdminGuard",
                "backend/src/auth/admin.guard.ts"
            ],
            ["backend/src/topics/topics.controller.ts", "DbService", "backend/src/db.service.ts"],
            ["ml/app/routes.py", "Store", "ml/app/store.py"]
        ]"#,
    );
    assert_eq!(got.get("targets").unwrap().get_index(1).unwrap(), &expected_targets);
    assert_eq!(
        got.get("guarded").unwrap().get_index(1).unwrap(),
        &parse_json(r#"[["backend/src/topics/topics.controller.ts"]]"#)
    );
}

#[test]
fn graph_query_enforces_views_and_limits() {
    let (_dir, db, base, _) = indexed();
    let mut store = Store::open(&db).unwrap();
    store
        .record_notes(
            REPO,
            &[knowledge::Note {
                pull: 1,
                path: "ml/app/store.py".into(),
                line: Some(2),
                author: "bob".into(),
                body: "b".into(),
                url: "u".into(),
                at: "2026-10-01T00:00:00Z".into(),
                state: "addressed".into(),
                human: true,
                missed: false,
            }],
        )
        .unwrap();
    drop(store);

    let body = r#"
from knowledge_api import Knowledge, QueryError
db, repo, base = sys.argv[1:4]
k = Knowledge.open(db, repo, base)
refused = {}
cases = (
    ('notes', 'SELECT * FROM notes'),
    ('other revision', 'SELECT * FROM main.entries'),
    ('table under a view', 'SELECT * FROM main.symbols'),
    ('notes in a common table', 'WITH n AS (SELECT * FROM main.notes) SELECT * FROM n'),
    ('shadowed view', 'WITH symbols AS (SELECT * FROM notes) SELECT * FROM symbols'),
    ('pragma', 'PRAGMA table_info(notes)'),
    ('write', "INSERT INTO meta (key, value) VALUES ('x', 'y')"),
    ('create', 'CREATE TEMP TABLE t (x)'),
    ('attach', "ATTACH DATABASE ':memory:' AS other"),
    ('two statements', 'SELECT 1; SELECT 2'),
    ('unknown column', 'SELECT nonsense FROM symbols'),
    ('empty', '   '),
)
for name, sql in cases:
    try:
        k.query(sql)
        refused[name] = None
    except QueryError as error:
        refused[name] = str(error)

endless = (
    'WITH RECURSIVE r(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM r) '
    'SELECT count(*) FROM r'
)
try:
    k.query(endless, seconds=0.2)
    refused['endless'] = None
except QueryError as error:
    refused['endless'] = str(error)

bounded = (
    'WITH RECURSIVE r(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM r LIMIT 100) '
    'SELECT x FROM r'
)
columns, rows, more = k.query(bounded)
k.close()
print(json.dumps({'refused': refused, 'rows': len(rows), 'more': more}))
"#;
    let got = kernel_json(body, &[&db.display().to_string(), REPO, &base]);
    let refused = got.get("refused").unwrap().as_object().unwrap();

    for name in [
        "notes",
        "other revision",
        "table under a view",
        "notes in a common table",
        "shadowed view",
        "pragma",
        "write",
        "create",
        "attach",
    ] {
        let message = refused
            .get(name)
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("{name} was allowed"));
        assert!(message.starts_with("not authorized"), "{name}: {message}");
    }

    assert!(refused.get("two statements").unwrap().is_string(), "{got}");
    let unknown = refused.get("unknown column").unwrap().as_str().unwrap();
    assert!(
        unknown.contains("no such column: nonsense")
            && unknown.contains("symbols(path, name, kind"),
        "{unknown}"
    );
    assert!(refused.get("empty").unwrap().is_string(), "{got}");
    assert!(
        refused
            .get("endless")
            .unwrap()
            .as_str()
            .unwrap()
            .starts_with("the query ran longer than 0.2s"),
        "{got}"
    );
    assert_eq!(
        (
            got.get("rows").and_then(|v| v.as_i64()),
            got.get("more").and_then(|v| v.as_bool())
        ),
        (Some(30), Some(true))
    );
}

#[test]
fn investigator_graph_request_and_errors() {
    let (dir, db, base, _) = indexed();
    let root = dir.path().join("repo");
    let body = r#"
import autoreview_deep as deep
from review_prompts import deep_task
root, db, repo, base = sys.argv[1:5]
r = deep.Repo(root, base)
r.graph = {'db': db, 'repo': repo, 'rev': base}
sql = "SELECT path, caller FROM calls WHERE callee = 'runWithBypass' ORDER BY path"
served = deep.serve_request(r, {'graph': {'sql': sql}})

try:
    deep.serve_request(r, {'graph': {'sql': 'SELECT caller FROM call'}})
    failed = None
except deep.Rejected as error:
    failed = str(error)

bare = deep.Repo(root, base)
try:
    deep.serve_request(bare, {'graph': {'sql': 'SELECT 1'}})
    unavailable = None
except deep.Rejected as error:
    unavailable = str(error)

out = {
    'served': served,
    'failed': failed,
    'unavailable': unavailable,
    'queries': r.graph_queries,
    'offered': '"graph"' in deep_task('claims', graph=deep.GRAPH_SCHEMA),
    'not offered': '"graph"' in deep_task('claims'),
}
print(json.dumps(out))
"#;
    let got = kernel_json(
        body,
        &[&root.display().to_string(), &db.display().to_string(), REPO, &base],
    );

    let expected_table = concat!(
        "path | caller\n",
        "backend/src/audit/audit.service.ts | record\n",
        "backend/src/topics/topics.controller.ts | list\n",
        "backend/src/topics/topics.controller.ts | purge",
    );
    let served = got.get("served").unwrap();
    assert_eq!(
        served.get_index(0).unwrap().as_str(),
        Some("graph SELECT path, caller FROM calls WHERE callee = 'runWithBypass' ORDER BY path -> 3 rows")
    );
    assert_eq!(served.get_index(1).unwrap().as_str(), Some(expected_table));

    let failed = got.get("failed").unwrap().as_str().unwrap();
    assert!(
        failed.starts_with("the query failed: no such table: call. The views: files(path, lang)"),
        "{failed}"
    );
    assert_eq!(
        got.get("unavailable").unwrap().as_str(),
        Some("no code graph is available for this repository")
    );
    assert_eq!(got.get("queries").and_then(|v| v.as_i64()), Some(1));
    assert_eq!(
        (
            got.get("offered").and_then(|v| v.as_bool()),
            got.get("not offered").and_then(|v| v.as_bool())
        ),
        (Some(true), Some(false))
    );
}

#[test]
fn schema_3_store_gains_graph_on_index() {
    let dir = TempDir::new("knowledge-schema3");
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let (base, _) = repository(&root);

    let db = dir.path().join("graph.db");
    index_tree(&db, REPO, &root, &base).unwrap();

    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(concat!(
        "DROP TABLE calls; DROP TABLE imports;",
        "ALTER TABLE symbols DROP COLUMN end_line;",
        "ALTER TABLE symbols DROP COLUMN parent;",
        "UPDATE blobs SET extractor = 1;",
        "UPDATE meta SET value = '3' WHERE key = 'schema_version';",
    ))
    .unwrap();
    drop(conn);

    let stats = index_tree(&db, REPO, &root, &base).unwrap();
    assert_eq!(stats.read, stats.files, "{stats:?}");

    let body = r#"
from knowledge_api import Knowledge
db, repo, base = sys.argv[1:4]
k = Knowledge.open(db, repo, base)
q = (
    "SELECT caller, end_line FROM calls "
    "JOIN symbols ON symbols.name = calls.caller AND symbols.path = calls.path "
    "WHERE callee = 'save'"
)
print(json.dumps(k.query(q)))
"#;
    let got = kernel_json(body, &[&db.display().to_string(), REPO, &base]);
    assert_eq!(got.get_index(1).unwrap(), &parse_json(r#"[["modify", 8]]"#));
}

#[test]
fn investigator_graph_queries_recorded() {
    let (dir, db, base, _) = indexed();
    let root = dir.path().join("repo");
    let body = r#"
import asyncio
import autoreview_deep as deep
root, db, repo, base = sys.argv[1:5]
r = deep.Repo(root, base)
r.graph = {'db': db, 'repo': repo, 'rev': base}

class Frames:
    def __init__(self):
        self.calls = []
        self.timings = []

    async def run(self, phase, items, **options):
        self.calls.append(items[0][2])
        if len(self.calls) == 1:
            q1 = "SELECT path, caller\n  FROM calls WHERE callee = 'runWithBypass'"
            reqs = [{'graph': {'sql': q1}}, {'graph': {'sql': 'SELECT * FROM notes'}}]
            return [{'requests': reqs, 'findings': [], 'done': False}]
        return [{'requests': [], 'findings': [], 'checked': [], 'done': True}]

frames = Frames()
out = asyncio.run(deep.investigate(
    frames, 'siblings', ['the diff'], r,
    rounds=3, model=None, thinking=None,
    cutoff=None, clock=lambda: 0.0, something_outside=False,
))
record = out['record']
second = '\n'.join(frames.calls[1])
result = {
    'graph': record['graph'],
    'queries': record['queries'],
    'requests': record['requests'],
    'rejected': record['rejected'],
    'served': 'backend/src/audit/audit.service.ts | record' in second,
    'refused': 'not authorized' in second,
}
print(json.dumps(result))
"#;
    let got = kernel_json(
        body,
        &[&root.display().to_string(), &db.display().to_string(), REPO, &base],
    );

    let expected = parse_json(
        r#"{
            "graph": 2,
            "queries": [
                "SELECT path, caller FROM calls WHERE callee = 'runWithBypass'",
                "SELECT * FROM notes"
            ],
            "requests": 1,
            "rejected": 1,
            "served": true,
            "refused": true
        }"#,
    );
    assert_eq!(got, expected);
}
