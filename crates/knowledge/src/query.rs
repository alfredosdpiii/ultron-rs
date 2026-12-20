//! Read-only Rust query helpers over `graph.db` for consumers like `ultron-workbench`.

use crate::extract::{Call, Construct, Import, Symbol};
use crate::store::{Error, Store, sql_params};

/// A file recorded in a revision tree (`entries` table).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeFile {
    pub path: String,
    pub blob: String,
    pub lang: String,
}

const LATEST_REV_SQL: &str = concat!(
    "SELECT t.rev FROM trees t JOIN repos r ON r.id = t.repo ",
    "WHERE r.name = ?1 ORDER BY t.indexed_at DESC, t.id DESC LIMIT 1",
);

const FILES_FOR_REV_SQL: &str = concat!(
    "SELECT e.path, e.blob, COALESCE(b.lang, '') ",
    "FROM entries e ",
    "JOIN trees t ON t.id = e.tree ",
    "JOIN repos r ON r.id = t.repo ",
    "LEFT JOIN blobs b ON b.oid = e.blob ",
    "WHERE r.name = ?1 AND t.rev = ?2 ",
    "ORDER BY e.path",
);

const SYMBOLS_FOR_BLOB_SQL: &str = concat!(
    "SELECT name, kind, line, COALESCE(end_line, line), parent ",
    "FROM symbols WHERE blob = ?1 ORDER BY line, name",
);

const IMPORTS_FOR_BLOB_SQL: &str =
    "SELECT module, name, line FROM imports WHERE blob = ?1 ORDER BY line, module";

const CALLS_FOR_BLOB_SQL: &str = concat!(
    "SELECT caller, callee, receiver, line ",
    "FROM calls WHERE blob = ?1 ORDER BY line, callee",
);

const CONSTRUCTS_FOR_BLOB_SQL: &str =
    "SELECT kind, line, count FROM constructs WHERE blob = ?1 ORDER BY line, kind";

impl Store {
    /// Returns the latest indexed revision name for `repo`, if any.
    pub fn latest_rev(&self, repo: &str) -> Result<Option<String>, Error> {
        Ok(self
            .conn()
            .query_row(LATEST_REV_SQL, sql_params![repo], |row| row.get(0))?)
    }

    /// Returns all indexed files and their git blob SHAs for `(repo, rev)`.
    pub fn files_for_rev(&self, repo: &str, rev: &str) -> Result<Vec<TreeFile>, Error> {
        let stmt = self.conn().prepare(FILES_FOR_REV_SQL)?;
        let mut files = Vec::new();
        for row in stmt.query(sql_params![repo, rev])? {
            let row = row?;
            files.push(TreeFile {
                path: row.get(0)?,
                blob: row.get(1)?,
                lang: row.get(2)?,
            });
        }
        Ok(files)
    }

    /// Returns all symbols extracted from a git `blob`.
    pub fn symbols_for_blob(&self, blob: &str) -> Result<Vec<Symbol>, Error> {
        let stmt = self.conn().prepare(SYMBOLS_FOR_BLOB_SQL)?;
        let mut symbols = Vec::new();
        for row in stmt.query(sql_params![blob])? {
            let row = row?;
            symbols.push(Symbol {
                name: row.get(0)?,
                kind: row.get(1)?,
                line: row.get(2)?,
                end_line: row.get(3)?,
                parent: row.get(4)?,
            });
        }
        Ok(symbols)
    }

    /// Returns all imports extracted from a git `blob`.
    pub fn imports_for_blob(&self, blob: &str) -> Result<Vec<Import>, Error> {
        let stmt = self.conn().prepare(IMPORTS_FOR_BLOB_SQL)?;
        let mut imports = Vec::new();
        for row in stmt.query(sql_params![blob])? {
            let row = row?;
            imports.push(Import {
                module: row.get(0)?,
                name: row.get(1)?,
                line: row.get(2)?,
            });
        }
        Ok(imports)
    }

    /// Returns all call sites extracted from a git `blob`.
    pub fn calls_for_blob(&self, blob: &str) -> Result<Vec<Call>, Error> {
        let stmt = self.conn().prepare(CALLS_FOR_BLOB_SQL)?;
        let mut calls = Vec::new();
        for row in stmt.query(sql_params![blob])? {
            let row = row?;
            calls.push(Call {
                caller: row.get(0)?,
                callee: row.get(1)?,
                receiver: row.get(2)?,
                line: row.get(3)?,
            });
        }
        Ok(calls)
    }

    /// Returns all constructs extracted from a git `blob`.
    pub fn constructs_for_blob(&self, blob: &str) -> Result<Vec<Construct>, Error> {
        let stmt = self.conn().prepare(CONSTRUCTS_FOR_BLOB_SQL)?;
        let mut constructs = Vec::new();
        for row in stmt.query(sql_params![blob])? {
            let row = row?;
            constructs.push(Construct {
                kind: row.get(0)?,
                line: row.get(1)?,
                count: row.get(2)?,
            });
        }
        Ok(constructs)
    }
}
