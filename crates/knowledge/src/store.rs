//! The store: schema, versioning and the writes the indexer makes.

use std::collections::HashSet;
use std::path::Path;

use ultron_sqlite::statement::Row;
use ultron_sqlite::{Connection, TransactionBehavior};

use crate::extract::{Call, Construct, Extracted, Import, Symbol};
use crate::relations::{Kind, Proposed, Relation};

/// The schema the kernel reader (`rlm/knowledge_api.py`) is written against. Bump it with every change to a table the
/// reader uses, and teach the reader the new version in the same change.
pub const SCHEMA_VERSION: i64 = 5;

/// Characters of a note's body kept.
pub const NOTE_CHARS: usize = 2000;

/// Trees kept per repository: enough for the reviews in flight and their re-reviews; older ones are dropped.
pub const TREES_PER_REPO: i64 = 50;

const BUSY_TIMEOUT_MS: usize = 60_000;

macro_rules! sql_params {
    ($($value:expr),* $(,)?) => {
        &[$(ultron_sqlite::Value::from($value)),*]
    };
}

pub(crate) use sql_params;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS repos (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
CREATE TABLE IF NOT EXISTS blobs (
    oid TEXT PRIMARY KEY,
    lang TEXT NOT NULL,
    extractor INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS constructs (
    blob TEXT NOT NULL,
    kind TEXT NOT NULL,
    line INTEGER NOT NULL,
    count INTEGER NOT NULL,
    PRIMARY KEY (blob, kind)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS constructs_kind ON constructs (kind, blob);
CREATE TABLE IF NOT EXISTS symbols (
    blob TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    line INTEGER NOT NULL,
    end_line INTEGER,
    parent TEXT
);
CREATE INDEX IF NOT EXISTS symbols_blob ON symbols (blob);
CREATE INDEX IF NOT EXISTS symbols_name ON symbols (name);
CREATE TABLE IF NOT EXISTS calls (
    blob TEXT NOT NULL,
    caller TEXT,
    callee TEXT NOT NULL,
    receiver TEXT,
    line INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS calls_blob ON calls (blob);
CREATE INDEX IF NOT EXISTS calls_callee ON calls (callee);
CREATE TABLE IF NOT EXISTS imports (
    blob TEXT NOT NULL,
    module TEXT NOT NULL,
    name TEXT,
    line INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS imports_blob ON imports (blob);
CREATE INDEX IF NOT EXISTS imports_module ON imports (module);
CREATE TABLE IF NOT EXISTS trees (
    id INTEGER PRIMARY KEY,
    repo INTEGER NOT NULL,
    rev TEXT NOT NULL,
    indexed_at INTEGER NOT NULL,
    UNIQUE (repo, rev)
);
CREATE TABLE IF NOT EXISTS entries (
    tree INTEGER NOT NULL,
    path TEXT NOT NULL,
    blob TEXT NOT NULL,
    PRIMARY KEY (tree, path)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS entries_blob ON entries (blob);
CREATE TABLE IF NOT EXISTS notes (
    id INTEGER PRIMARY KEY,
    repo INTEGER NOT NULL,
    pull INTEGER NOT NULL,
    path TEXT NOT NULL,
    line INTEGER,
    author TEXT NOT NULL,
    body TEXT NOT NULL,
    url TEXT NOT NULL,
    at TEXT NOT NULL,
    state TEXT NOT NULL,
    human INTEGER NOT NULL DEFAULT 1,
    missed INTEGER NOT NULL DEFAULT 0,
    accepted INTEGER NOT NULL DEFAULT 0,
    rejected INTEGER NOT NULL DEFAULT 0,
    UNIQUE (repo, url)
);
CREATE INDEX IF NOT EXISTS notes_path ON notes (repo, path);
CREATE TABLE IF NOT EXISTS relation_scans (
    blob TEXT NOT NULL,
    version INTEGER NOT NULL,
    PRIMARY KEY (blob, version)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS relations (
    id INTEGER PRIMARY KEY,
    blob TEXT NOT NULL,
    kind TEXT NOT NULL,
    subject TEXT NOT NULL,
    object TEXT NOT NULL,
    line INTEGER NOT NULL,
    quote TEXT NOT NULL,
    context TEXT NOT NULL,
    status TEXT NOT NULL,
    checked_by TEXT,
    rung TEXT,
    model TEXT,
    confidence REAL
);
CREATE INDEX IF NOT EXISTS relations_blob ON relations (blob);
CREATE TABLE IF NOT EXISTS relation_entries (
    tree INTEGER NOT NULL,
    path TEXT NOT NULL,
    blob TEXT NOT NULL,
    PRIMARY KEY (tree, path)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS relation_entries_blob ON relation_entries (blob);
";

/// A rule (a person's addressed review comment) with the fates of the findings that cited it.
#[derive(Debug, Clone, PartialEq)]
pub struct RuleCredit {
    pub id: i64,
    pub path: String,
    pub body: String,
    pub url: String,
    pub accepted: i64,
    pub rejected: i64,
}

/// A review comment, as [`Store::record_notes`] keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub pull: i64,
    pub path: String,
    pub line: Option<i64>,
    pub author: String,
    pub body: String,
    /// The comment's URL: a note is recorded once, its state updated.
    pub url: String,
    /// ISO time the comment was made.
    pub at: String,
    /// `addressed` (resolved), `outdated` (a later commit changed its lines, unresolved) or `open`.
    pub state: String,
    /// Written by a person: not a bot, not a reviewing account. Only a person's addressed comment is a rule.
    pub human: bool,
    /// This reviewer reviewed the pull request and raised nothing at the comment's place: a miss to learn from.
    pub missed: bool,
}

/// The judge's verdict on a relation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settled {
    Accepted,
    Rejected,
    /// The judge was not sure and nothing settled it: a person may.
    Review,
}

impl Settled {
    pub fn name(self) -> &'static str {
        match self {
            Settled::Accepted => "accepted",
            Settled::Rejected => "rejected",
            Settled::Review => "review",
        }
    }

    pub fn parse(name: &str) -> Option<Settled> {
        [Settled::Accepted, Settled::Rejected, Settled::Review]
            .into_iter()
            .find(|settled| settled.name() == name)
    }
}

/// [`Store::settle_relations`]: one relation's verdict and who gave it.
#[derive(Clone, Debug, PartialEq)]
pub struct Settlement {
    pub id: i64,
    pub status: Settled,
    pub backend: Option<String>,
    pub rung: Option<String>,
    pub model: Option<String>,
    pub confidence: Option<f64>,
}

const SYMBOL_COLUMNS_4: [(&str, &str); 2] = [("end_line", "INTEGER"), ("parent", "TEXT")];

const NOTE_COLUMNS_3: [(&str, &str); 4] = [
    ("human", "INTEGER NOT NULL DEFAULT 1"),
    ("missed", "INTEGER NOT NULL DEFAULT 0"),
    ("accepted", "INTEGER NOT NULL DEFAULT 0"),
    ("rejected", "INTEGER NOT NULL DEFAULT 0"),
];

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<ultron_sqlite::Error> for Error {
    fn from(error: ultron_sqlite::Error) -> Self {
        Self(format!("knowledge store: {error}"))
    }
}

pub struct Store {
    conn: Connection,
}

impl Store {
    /// Opens (creating when absent) the store at `path`, private to the user. WAL lets the kernel read while a
    /// review indexes; writers wait for each other instead of failing.
    pub fn open(path: &Path) -> Result<Self, Error> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .map_err(|error| Error(format!("{}: {error}", parent.display())))?;
        }
        let conn = Connection::open(path)?;
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        conn.busy_timeout(BUSY_TIMEOUT_MS)?;
        conn.query_row("PRAGMA journal_mode=WAL", &[], |row| row.get::<String>(0))?;
        conn.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;")?;
        let store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    fn table_columns(&self, table: &str) -> Result<Vec<String>, Error> {
        let statement = self
            .conn
            .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))?;
        let mut names = Vec::new();
        for row in statement.query(&[])? {
            names.push(row?.get::<String>(0)?);
        }
        Ok(names)
    }

    fn add_missing_columns(&self, table: &str, wanted: &[(&str, &str)]) -> Result<(), Error> {
        let have = self.table_columns(table)?;
        for (column, definition) in wanted {
            if !have.iter().any(|name| name == column) {
                self.conn
                    .execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"))?;
            }
        }
        Ok(())
    }

    fn upgrade_schema(&self, old: i64) -> Result<(), Error> {
        self.add_missing_columns("notes", &NOTE_COLUMNS_3)?;
        self.add_missing_columns("symbols", &SYMBOL_COLUMNS_4)?;
        if old <= 2 {
            self.conn
                .execute("UPDATE notes SET state = 'outdated' WHERE state = 'addressed'", &[])?;
            self.conn
                .execute("DELETE FROM meta WHERE key LIKE 'notes_backfilled:%'", &[])?;
        }
        self.conn.execute(
            "UPDATE meta SET value = ?1 WHERE key = 'schema_version'",
            sql_params![SCHEMA_VERSION.to_string()],
        )?;
        Ok(())
    }

    fn migrate(&self) -> Result<(), Error> {
        self.conn.execute_batch(SCHEMA)?;
        let found = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'schema_version'", &[], |row| {
                row.get::<String>(0)
            })?;
        match found.as_deref().map(str::parse::<i64>) {
            None => {
                self.conn.execute(
                    "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)",
                    sql_params![SCHEMA_VERSION.to_string()],
                )?;
            }
            Some(Ok(SCHEMA_VERSION)) => {}
            Some(Ok(old @ 1..=4)) => self.upgrade_schema(old)?,
            Some(Ok(version)) if version > SCHEMA_VERSION => {
                return Err(Error(format!(
                    "the knowledge store has schema {version}, newer than this build's {SCHEMA_VERSION}"
                )));
            }
            Some(other) => {
                return Err(Error(format!(
                    "the knowledge store has an unknown schema version ({other:?})"
                )));
            }
        }
        Ok(())
    }

    /// The blobs among `oids` that are already indexed by extractor `version`.
    pub fn known_blobs(&self, oids: &[&str], version: i64) -> Result<HashSet<String>, Error> {
        let mut known = HashSet::new();
        for oid in oids {
            let exists = self
                .conn
                .query_row(
                    "SELECT 1 FROM blobs WHERE oid = ?1 AND extractor = ?2",
                    sql_params![*oid, version],
                    |row| row.get::<i64>(0),
                )?
                .is_some();
            if exists {
                known.insert((*oid).to_string());
            }
        }
        Ok(known)
    }

    /// Records one revision: the newly read blobs, then the tree's path-to-blob table, in one transaction. Returns
    /// the tree's id.
    pub fn record_tree(
        &mut self,
        repo: &str,
        rev: &str,
        entries: &[(String, String)],
        blobs: &[(String, String, Extracted)],
        version: i64,
        indexed_at: i64,
    ) -> Result<i64, Error> {
        let tx = self.conn.transaction()?;
        write_blobs(&self.conn, blobs, version)?;
        let repo_id = upsert_repo(&self.conn, repo)?;
        let tree = upsert_tree(&self.conn, repo_id, rev, indexed_at)?;
        replace_tree_entries(&self.conn, tree, entries)?;
        prune_old_trees(&self.conn, repo_id, tree)?;
        tx.commit()?;
        Ok(tree)
    }

    /// Records review comments of `repo`, in one transaction: a new one is added, a known one (by URL) gets its
    /// current state, line and body. Returns how many were new.
    pub fn record_notes(&mut self, repo: &str, notes: &[Note]) -> Result<usize, Error> {
        let tx = self.conn.transaction()?;
        let repo_id = upsert_repo(&self.conn, repo)?;
        let added = upsert_note_rows(&self.conn, repo_id, notes)?;
        tx.commit()?;
        Ok(added)
    }

    /// Credit to rules (notes, by id) from the fates of the findings that cited them: `true` accepted. Ids of
    /// another repository are passed over. Returns how many rules were credited.
    pub fn credit_rules(&mut self, repo: &str, credits: &[(i64, bool)]) -> Result<usize, Error> {
        const SQL: &str = concat!(
            "UPDATE notes SET accepted = accepted + ?3, rejected = rejected + ?4 ",
            "WHERE id = ?1 AND repo = (SELECT id FROM repos WHERE name = ?2)",
        );
        let tx = self.conn.transaction()?;
        let mut credited = 0;
        for (id, accepted) in credits {
            let (yes, no): (i64, i64) = if *accepted { (1, 0) } else { (0, 1) };
            credited += self.conn.execute(SQL, sql_params![*id, repo, yes, no])?;
        }
        tx.commit()?;
        Ok(credited)
    }

    /// Marks the comments of `logins` (the reviewing accounts) and of GitHub Apps (`...[bot]`) as not a person's:
    /// the reviewer learns from people, never from its own text. Returns how many notes changed.
    pub fn mark_not_human(&self, repo: &str, logins: &[String]) -> Result<usize, Error> {
        const BOT_SQL: &str = concat!(
            "UPDATE notes SET human = 0 WHERE human = 1 ",
            "AND author LIKE '%[bot]' AND repo = (SELECT id FROM repos WHERE name = ?1)",
        );
        const LOGIN_SQL: &str = concat!(
            "UPDATE notes SET human = 0 WHERE human = 1 ",
            "AND lower(author) = lower(?2) AND repo = (SELECT id FROM repos WHERE name = ?1)",
        );
        let mut changed = self.conn.execute(BOT_SQL, sql_params![repo])?;
        for login in logins {
            changed += self
                .conn
                .execute(LOGIN_SQL, sql_params![repo, login.as_str()])?;
        }
        Ok(changed)
    }

    /// The rules of `repo` findings have cited (credit from at least one fate), most accepted first.
    pub fn credited_rules(&self, repo: &str) -> Result<Vec<RuleCredit>, Error> {
        const SQL: &str = concat!(
            "SELECT n.id, n.path, n.body, n.url, n.accepted, n.rejected ",
            "FROM notes n JOIN repos r ON r.id = n.repo ",
            "WHERE r.name = ?1 AND n.accepted + n.rejected > 0 ",
            "ORDER BY n.accepted DESC, n.id",
        );
        let stmt = self.conn.prepare(SQL)?;
        let mut rules = Vec::new();
        for row in stmt.query(sql_params![repo])? {
            let row = row?;
            rules.push(RuleCredit {
                id: row.get(0)?,
                path: row.get(1)?,
                body: row.get(2)?,
                url: row.get(3)?,
                accepted: row.get(4)?,
                rejected: row.get(5)?,
            });
        }
        Ok(rules)
    }

    /// A rule's credit: (accepted, rejected, missed, human).
    pub fn rule_credit(&self, id: i64) -> Result<Option<(i64, i64, bool, bool)>, Error> {
        let sql = "SELECT accepted, rejected, missed, human FROM notes WHERE id = ?1";
        let row = self.conn.query_row(sql, sql_params![id], |row| {
            let accepted = row.get(0)?;
            let rejected = row.get(1)?;
            let missed = row.get(2)?;
            let human = row.get(3)?;
            Ok((accepted, rejected, missed, human))
        })?;
        Ok(row)
    }

    /// The id of the note at `url` in `repo`.
    pub fn note_id(&self, repo: &str, url: &str) -> Result<Option<i64>, Error> {
        Ok(self.conn.query_row(
            "SELECT n.id FROM notes n JOIN repos r ON r.id = n.repo WHERE r.name = ?1 AND n.url = ?2",
            sql_params![repo, url],
            |row| row.get(0),
        )?)
    }

    /// A value the host keeps beside the graph (`meta`), such as when a repository's notes were backfilled.
    pub fn meta(&self, key: &str) -> Result<Option<String>, Error> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", sql_params![key], |row| {
                row.get(0)
            })?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<(), Error> {
        const SQL: &str = concat!(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ",
            "ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        );
        if key == "schema_version" {
            return Err(Error("the schema version is the store's own".into()));
        }
        self.conn.execute(SQL, sql_params![key, value])?;
        Ok(())
    }

    /// The tree of `repo` at commit `rev`, when it was recorded.
    pub fn tree_id(&self, repo: &str, rev: &str) -> Result<Option<i64>, Error> {
        Ok(self.conn.query_row(
            "SELECT t.id FROM trees t JOIN repos r ON r.id = t.repo WHERE r.name = ?1 AND t.rev = ?2",
            sql_params![repo, rev],
            |row| row.get(0),
        )?)
    }

    /// The blobs among `oids` the relation proposer of `version` has read.
    pub fn scanned_blobs(&self, oids: &[&str], version: i64) -> Result<HashSet<String>, Error> {
        let mut known = HashSet::new();
        for oid in oids {
            let exists = self
                .conn
                .query_row(
                    "SELECT 1 FROM relation_scans WHERE blob = ?1 AND version = ?2",
                    sql_params![*oid, version],
                    |row| row.get::<i64>(0),
                )?
                .is_some();
            if exists {
                known.insert((*oid).to_string());
            }
        }
        Ok(known)
    }

    /// Records what the proposer of `version` read from newly scanned blobs and which files of `tree` were read
    /// for relations, in one transaction. A blob already recorded at `version` is kept as it is.
    pub fn record_relations(
        &mut self,
        tree: i64,
        entries: &[(String, String)],
        scanned: &[(String, Vec<Proposed>)],
        version: i64,
    ) -> Result<(), Error> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        write_scanned_relations(&self.conn, scanned, version)?;
        upsert_relation_entries(&self.conn, tree, entries)?;
        tx.commit()?;
        Ok(())
    }

    /// The files of `tree` read for relations so far.
    pub fn relation_paths(&self, tree: i64) -> Result<Vec<String>, Error> {
        let stmt = self
            .conn
            .prepare("SELECT path FROM relation_entries WHERE tree = ?1 ORDER BY path")?;
        let mut paths = Vec::new();
        for row in stmt.query(sql_params![tree])? {
            paths.push(row?.get::<String>(0)?);
        }
        Ok(paths)
    }

    /// The relations of the files of `tree` read for relations, in path and line order; `paths` (when given)
    /// narrows them to those files.
    pub fn relations(&self, tree: i64, paths: Option<&[String]>) -> Result<Vec<Relation>, Error> {
        const SQL: &str = concat!(
            "SELECT r.id, r.kind, r.subject, r.object, e.path, r.blob, r.line, ",
            "r.quote, r.context, r.status, r.checked_by, r.rung, r.model, r.confidence ",
            "FROM relation_entries e JOIN relations r ON r.blob = e.blob ",
            "WHERE e.tree = ?1 ORDER BY e.path, r.line, r.id",
        );
        let stmt = self.conn.prepare(SQL)?;
        let wanted: Option<HashSet<&str>> =
            paths.map(|list| list.iter().map(String::as_str).collect());
        let mut out = Vec::new();
        for row in stmt.query(sql_params![tree])? {
            let row = row?;
            let core = read_relation_core(&row)?;
            let meta = read_relation_meta(&row)?;
            if let Some(relation) = build_relation(core, meta, wanted.as_ref()) {
                out.push(relation);
            }
        }
        Ok(out)
    }

    /// Records the judge's verdicts on proposed relations (or ones it sent for review before), in one
    /// transaction; a relation plain code settled, or the judge already accepted or rejected, keeps its verdict.
    /// Returns how many changed.
    pub fn settle_relations(&mut self, verdicts: &[Settlement]) -> Result<usize, Error> {
        const SQL: &str = concat!(
            "UPDATE relations SET status = ?2, checked_by = ?3, rung = ?4, ",
            "model = ?5, confidence = ?6 ",
            "WHERE id = ?1 AND status IN ('proposed', 'review')",
        );
        let tx = self.conn.transaction()?;
        let mut changed = 0;
        for verdict in verdicts {
            let params = sql_params![
                verdict.id,
                verdict.status.name(),
                verdict.backend.as_deref(),
                verdict.rung.as_deref(),
                verdict.model.as_deref(),
                verdict.confidence
            ];
            changed += self.conn.execute(SQL, params)?;
        }
        tx.commit()?;
        Ok(changed)
    }

    /// How many trees the store holds for `repo`.
    pub fn tree_count(&self, repo: &str) -> Result<i64, Error> {
        let count = self.conn.query_row(
            "SELECT COUNT(*) FROM trees t JOIN repos r ON r.id = t.repo WHERE r.name = ?1",
            sql_params![repo],
            |row| row.get::<i64>(0),
        )?;
        Ok(count.unwrap_or(0))
    }
}

fn clear_blob_rows(conn: &Connection, oid: &str) -> Result<(), Error> {
    conn.execute("DELETE FROM constructs WHERE blob = ?1", sql_params![oid])?;
    conn.execute("DELETE FROM symbols WHERE blob = ?1", sql_params![oid])?;
    conn.execute("DELETE FROM calls WHERE blob = ?1", sql_params![oid])?;
    conn.execute("DELETE FROM imports WHERE blob = ?1", sql_params![oid])?;
    Ok(())
}

fn insert_blob_constructs(conn: &Connection, oid: &str, constructs: &[Construct]) -> Result<(), Error> {
    for Construct { kind, line, count } in constructs {
        conn.execute(
            "INSERT INTO constructs (blob, kind, line, count) VALUES (?1, ?2, ?3, ?4)",
            sql_params![oid, kind.as_str(), *line, *count],
        )?;
    }
    Ok(())
}

fn insert_blob_symbols(conn: &Connection, oid: &str, symbols: &[Symbol]) -> Result<(), Error> {
    for Symbol {
        name,
        kind,
        line,
        end_line,
        parent,
    } in symbols
    {
        conn.execute(
            "INSERT INTO symbols (blob, name, kind, line, end_line, parent) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            sql_params![oid, name.as_str(), kind.as_str(), *line, *end_line, parent.as_deref()],
        )?;
    }
    Ok(())
}

fn insert_blob_calls(conn: &Connection, oid: &str, calls: &[Call]) -> Result<(), Error> {
    for Call {
        caller,
        callee,
        receiver,
        line,
    } in calls
    {
        conn.execute(
            "INSERT INTO calls (blob, caller, callee, receiver, line) VALUES (?1, ?2, ?3, ?4, ?5)",
            sql_params![oid, caller.as_deref(), callee.as_str(), receiver.as_deref(), *line],
        )?;
    }
    Ok(())
}

fn insert_blob_imports(conn: &Connection, oid: &str, imports: &[Import]) -> Result<(), Error> {
    for Import { module, name, line } in imports {
        conn.execute(
            "INSERT INTO imports (blob, module, name, line) VALUES (?1, ?2, ?3, ?4)",
            sql_params![oid, module.as_str(), name.as_deref(), *line],
        )?;
    }
    Ok(())
}

fn write_single_blob(
    conn: &Connection,
    oid: &str,
    lang: &str,
    extracted: &Extracted,
    version: i64,
) -> Result<(), Error> {
    const UPSERT_BLOB_SQL: &str = concat!(
        "INSERT INTO blobs (oid, lang, extractor) VALUES (?1, ?2, ?3) ",
        "ON CONFLICT (oid) DO UPDATE SET lang = excluded.lang, extractor = excluded.extractor",
    );
    conn.execute(UPSERT_BLOB_SQL, sql_params![oid, lang, version])?;
    clear_blob_rows(conn, oid)?;
    insert_blob_constructs(conn, oid, &extracted.constructs)?;
    insert_blob_symbols(conn, oid, &extracted.symbols)?;
    insert_blob_calls(conn, oid, &extracted.calls)?;
    insert_blob_imports(conn, oid, &extracted.imports)?;
    Ok(())
}

fn write_blobs(conn: &Connection, blobs: &[(String, String, Extracted)], version: i64) -> Result<(), Error> {
    for (oid, lang, extracted) in blobs {
        write_single_blob(conn, oid, lang, extracted, version)?;
    }
    Ok(())
}

fn upsert_repo(conn: &Connection, repo: &str) -> Result<i64, Error> {
    conn.execute(
        "INSERT INTO repos (name) VALUES (?1) ON CONFLICT (name) DO NOTHING",
        sql_params![repo],
    )?;
    conn.query_row("SELECT id FROM repos WHERE name = ?1", sql_params![repo], |row| {
        row.get::<i64>(0)
    })?
    .ok_or_else(|| Error(format!("repo {repo} missing after upsert")))
}

fn upsert_tree(conn: &Connection, repo_id: i64, rev: &str, indexed_at: i64) -> Result<i64, Error> {
    const UPSERT_TREE_SQL: &str = concat!(
        "INSERT INTO trees (repo, rev, indexed_at) VALUES (?1, ?2, ?3) ",
        "ON CONFLICT (repo, rev) DO UPDATE SET indexed_at = excluded.indexed_at",
    );
    conn.execute(UPSERT_TREE_SQL, sql_params![repo_id, rev, indexed_at])?;
    conn.query_row(
        "SELECT id FROM trees WHERE repo = ?1 AND rev = ?2",
        sql_params![repo_id, rev],
        |row| row.get::<i64>(0),
    )?
    .ok_or_else(|| Error(format!("tree {rev} missing after upsert")))
}

fn replace_tree_entries(conn: &Connection, tree: i64, entries: &[(String, String)]) -> Result<(), Error> {
    conn.execute("DELETE FROM entries WHERE tree = ?1", sql_params![tree])?;
    for (path, oid) in entries {
        conn.execute(
            "INSERT INTO entries (tree, path, blob) VALUES (?1, ?2, ?3)",
            sql_params![tree, path.as_str(), oid.as_str()],
        )?;
    }
    Ok(())
}

const PRUNE_ORPHAN_BLOBS_SQL: &str = concat!(
    "DELETE FROM constructs WHERE blob NOT IN (SELECT blob FROM entries);",
    "DELETE FROM symbols WHERE blob NOT IN (SELECT blob FROM entries);",
    "DELETE FROM calls WHERE blob NOT IN (SELECT blob FROM entries);",
    "DELETE FROM imports WHERE blob NOT IN (SELECT blob FROM entries);",
    "DELETE FROM blobs WHERE oid NOT IN (SELECT blob FROM entries);",
    "DELETE FROM relations WHERE blob NOT IN (SELECT blob FROM relation_entries);",
    "DELETE FROM relation_scans WHERE blob NOT IN (SELECT blob FROM relation_entries);",
);

fn prune_old_trees(conn: &Connection, repo_id: i64, keep_tree: i64) -> Result<(), Error> {
    const DROP_TREES_SQL: &str = concat!(
        "DELETE FROM trees WHERE repo = ?1 AND id != ?2 ",
        "AND id NOT IN (SELECT tree FROM entries UNION SELECT tree FROM relation_entries)",
    );
    for table in ["entries", "relation_entries"] {
        let sql = format!(
            concat!(
                "DELETE FROM {table} WHERE tree IN (",
                "SELECT id FROM trees WHERE repo = ?1 ",
                "ORDER BY indexed_at DESC, id DESC LIMIT -1 OFFSET ?2)",
            ),
            table = table,
        );
        conn.execute(&sql, sql_params![repo_id, TREES_PER_REPO])?;
    }
    let dropped = conn.execute(DROP_TREES_SQL, sql_params![repo_id, keep_tree])?;
    if dropped > 0 {
        conn.execute_batch(PRUNE_ORPHAN_BLOBS_SQL)?;
    }
    Ok(())
}

fn upsert_note_rows(conn: &Connection, repo_id: i64, notes: &[Note]) -> Result<usize, Error> {
    const UPSERT_NOTE_SQL: &str = concat!(
        "INSERT INTO notes (repo, pull, path, line, author, body, url, at, state, human, missed) ",
        "VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) ",
        "ON CONFLICT (repo, url) DO UPDATE SET ",
        "path = excluded.path, line = excluded.line, body = excluded.body, ",
        "state = excluded.state, human = excluded.human, missed = MAX(missed, excluded.missed)",
    );
    let mut added = 0;
    for note in notes {
        let known = conn
            .query_row(
                "SELECT 1 FROM notes WHERE repo = ?1 AND url = ?2",
                sql_params![repo_id, note.url.as_str()],
                |row| row.get::<i64>(0),
            )?
            .is_some();
        if !known {
            added += 1;
        }
        let body: String = note.body.chars().take(NOTE_CHARS).collect();
        let params = sql_params![
            repo_id,
            note.pull,
            note.path.as_str(),
            note.line,
            note.author.as_str(),
            body,
            note.url.as_str(),
            note.at.as_str(),
            note.state.as_str(),
            note.human,
            note.missed
        ];
        conn.execute(UPSERT_NOTE_SQL, params)?;
    }
    Ok(added)
}

fn insert_proposed_relations(conn: &Connection, oid: &str, proposed: &[Proposed]) -> Result<(), Error> {
    const INSERT_REL_SQL: &str = concat!(
        "INSERT INTO relations (blob, kind, subject, object, line, quote, context, status, checked_by) ",
        "VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    );
    for relation in proposed {
        let (status, checked_by) = if relation.certain {
            ("accepted", Some("code"))
        } else {
            ("proposed", None)
        };
        let params = sql_params![
            oid,
            relation.kind.name(),
            relation.subject.as_str(),
            relation.object.as_str(),
            relation.line,
            relation.quote.as_str(),
            relation.context.as_str(),
            status,
            checked_by
        ];
        conn.execute(INSERT_REL_SQL, params)?;
    }
    Ok(())
}

fn record_blob_scan(conn: &Connection, oid: &str, version: i64) -> Result<bool, Error> {
    let recorded = conn
        .query_row(
            "SELECT 1 FROM relation_scans WHERE blob = ?1 AND version = ?2",
            sql_params![oid, version],
            |row| row.get::<i64>(0),
        )?
        .is_some();
    if recorded {
        return Ok(false);
    }
    conn.execute("DELETE FROM relations WHERE blob = ?1", sql_params![oid])?;
    conn.execute("DELETE FROM relation_scans WHERE blob = ?1", sql_params![oid])?;
    conn.execute(
        "INSERT INTO relation_scans (blob, version) VALUES (?1, ?2)",
        sql_params![oid, version],
    )?;
    Ok(true)
}

fn write_scanned_relations(
    conn: &Connection,
    scanned: &[(String, Vec<Proposed>)],
    version: i64,
) -> Result<(), Error> {
    for (oid, proposed) in scanned {
        if record_blob_scan(conn, oid, version)? {
            insert_proposed_relations(conn, oid, proposed)?;
        }
    }
    Ok(())
}

fn upsert_relation_entries(conn: &Connection, tree: i64, entries: &[(String, String)]) -> Result<(), Error> {
    const SQL: &str = concat!(
        "INSERT INTO relation_entries (tree, path, blob) VALUES (?1, ?2, ?3) ",
        "ON CONFLICT (tree, path) DO UPDATE SET blob = excluded.blob",
    );
    for (path, oid) in entries {
        conn.execute(SQL, sql_params![tree, path.as_str(), oid.as_str()])?;
    }
    Ok(())
}

struct RelationCore {
    id: i64,
    kind: String,
    subject: String,
    object: String,
    path: String,
    blob: String,
    line: i64,
}

struct RelationMeta {
    quote: String,
    context: String,
    status: String,
    checked_by: Option<String>,
    rung: Option<String>,
    model: Option<String>,
    confidence: Option<f64>,
}

fn read_relation_core(row: &Row<'_>) -> Result<RelationCore, ultron_sqlite::Error> {
    Ok(RelationCore {
        id: row.get(0)?,
        kind: row.get(1)?,
        subject: row.get(2)?,
        object: row.get(3)?,
        path: row.get(4)?,
        blob: row.get(5)?,
        line: row.get(6)?,
    })
}

fn read_relation_meta(row: &Row<'_>) -> Result<RelationMeta, ultron_sqlite::Error> {
    Ok(RelationMeta {
        quote: row.get(7)?,
        context: row.get(8)?,
        status: row.get(9)?,
        checked_by: row.get(10)?,
        rung: row.get(11)?,
        model: row.get(12)?,
        confidence: row.get(13)?,
    })
}

fn build_relation(
    core: RelationCore,
    meta: RelationMeta,
    wanted: Option<&HashSet<&str>>,
) -> Option<Relation> {
    if wanted.is_some_and(|paths| !paths.contains(core.path.as_str())) {
        return None;
    }
    let kind = Kind::parse(&core.kind)?;
    let subject = if core.subject.is_empty() {
        core.path.clone()
    } else {
        format!("{}::{}", core.path, core.subject)
    };
    Some(Relation {
        id: core.id,
        kind,
        subject,
        object: core.object,
        path: core.path,
        blob: core.blob,
        line: core.line,
        quote: meta.quote,
        context: meta.context,
        status: meta.status,
        checked_by: meta.checked_by,
        rung: meta.rung,
        model: meta.model,
        confidence: meta.confidence,
    })
}
