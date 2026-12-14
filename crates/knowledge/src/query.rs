//! Read-only Rust query helpers over `graph.db` for consumers like `ultron-workbench`.

use rusqlite::{OptionalExtension, params};

use crate::extract::{Call, Construct, Import, Symbol};
use crate::store::{Error, Store};

/// A file recorded in a revision tree (`entries` table).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeFile {
    pub path: String,
    pub blob: String,
    pub lang: String,
}

impl Store {
    /// Returns the latest indexed revision name for `repo`, if any.
    pub fn latest_rev(&self, repo: &str) -> Result<Option<String>, Error> {
        let rev = self
            .conn()
            .query_row(
                "SELECT t.rev FROM trees t JOIN repos r ON r.id = t.repo \
                 WHERE r.name = ?1 ORDER BY t.indexed_at DESC, t.id DESC LIMIT 1",
                params![repo],
                |row| row.get(0),
            )
            .optional()?;
        Ok(rev)
    }

    /// Returns all indexed files and their git blob SHAs for `(repo, rev)`.
    pub fn files_for_rev(&self, repo: &str, rev: &str) -> Result<Vec<TreeFile>, Error> {
        let mut stmt = self.conn().prepare(
            "SELECT e.path, e.blob, COALESCE(b.lang, '') \
             FROM entries e \
             JOIN trees t ON t.id = e.tree \
             JOIN repos r ON r.id = t.repo \
             LEFT JOIN blobs b ON b.oid = e.blob \
             WHERE r.name = ?1 AND t.rev = ?2 \
             ORDER BY e.path",
        )?;
        let rows = stmt.query_map(params![repo, rev], |row| {
            Ok(TreeFile {
                path: row.get(0)?,
                blob: row.get(1)?,
                lang: row.get(2)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
    }

    /// Returns all symbols extracted from a git `blob`.
    pub fn symbols_for_blob(&self, blob: &str) -> Result<Vec<Symbol>, Error> {
        let mut stmt = self.conn().prepare(
            "SELECT name, kind, line, COALESCE(end_line, line), parent \
             FROM symbols WHERE blob = ?1 ORDER BY line, name",
        )?;
        let rows = stmt.query_map(params![blob], |row| {
            Ok(Symbol {
                name: row.get(0)?,
                kind: row.get(1)?,
                line: row.get(2)?,
                end_line: row.get(3)?,
                parent: row.get(4)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
    }

    /// Returns all imports extracted from a git `blob`.
    pub fn imports_for_blob(&self, blob: &str) -> Result<Vec<Import>, Error> {
        let mut stmt = self
            .conn()
            .prepare("SELECT module, name, line FROM imports WHERE blob = ?1 ORDER BY line, module")?;
        let rows = stmt.query_map(params![blob], |row| {
            Ok(Import {
                module: row.get(0)?,
                name: row.get(1)?,
                line: row.get(2)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
    }

    /// Returns all call sites extracted from a git `blob`.
    pub fn calls_for_blob(&self, blob: &str) -> Result<Vec<Call>, Error> {
        let mut stmt = self
            .conn()
            .prepare("SELECT caller, callee, receiver, line FROM calls WHERE blob = ?1 ORDER BY line, callee")?;
        let rows = stmt.query_map(params![blob], |row| {
            Ok(Call {
                caller: row.get(0)?,
                callee: row.get(1)?,
                receiver: row.get(2)?,
                line: row.get(3)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
    }

    /// Returns all constructs extracted from a git `blob`.
    pub fn constructs_for_blob(&self, blob: &str) -> Result<Vec<Construct>, Error> {
        let mut stmt = self
            .conn()
            .prepare("SELECT kind, line, count FROM constructs WHERE blob = ?1 ORDER BY line, kind")?;
        let rows = stmt.query_map(params![blob], |row| {
            Ok(Construct {
                kind: row.get(0)?,
                line: row.get(1)?,
                count: row.get(2)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
    }
}
