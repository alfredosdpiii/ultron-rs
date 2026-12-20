//! Prepared statements, row iteration, and typed column reads.

use sqlite_shim as ffi;

use crate::connection::Connection;
use crate::error::{Error, Result};
use crate::value::{FromSql, Value};

/// A prepared statement bound to the connection that created it.
pub struct Statement<'connection> {
    pub(crate) inner: ffi::Statement,
    // Ties the statement's lifetime to its connection so Rust prevents a
    // statement from outliving the database it queries.
    pub(crate) connection: std::marker::PhantomData<&'connection Connection>,
}

impl Statement<'_> {
    /// Binds positional parameters in order; the list length must match
    /// the statement's parameter count.
    pub fn bind(&self, params: &[Value]) -> Result<()> {
        let expected = ffi::bind_parameter_count(&self.inner);
        if params.len() != expected {
            return Err(Error::Sqlite(ffi::SqliteError {
                code: 1,
                message: format!(
                    "statement takes {expected} parameters, {} were bound",
                    params.len()
                ),
            }));
        }

        for (offset, value) in params.iter().enumerate() {
            // Sqlite parameter indexes are 1-based.
            self.bind_one(offset + 1, value)?;
        }

        Ok(())
    }

    fn bind_one(&self, index: usize, value: &Value) -> Result<()> {
        match value {
            Value::Null => ffi::bind_null(&self.inner, index),
            Value::Integer(number) => ffi::bind_int64(&self.inner, index, *number),
            Value::Real(number) => ffi::bind_double(&self.inner, index, *number),
            Value::Text(text) => ffi::bind_text(&self.inner, index, text),
            Value::Blob(bytes) => ffi::bind_blob(&self.inner, index, bytes),
        }
        .map_err(Error::from)
    }

    /// Number of result columns.
    pub fn column_count(&self) -> usize {
        ffi::column_count(&self.inner)
    }

    /// Result column names in order.
    pub fn column_names(&self) -> Vec<String> {
        let count = self.column_count();

        (0..count)
            .map(|index| ffi::column_name(&self.inner, index))
            .collect()
    }

    /// Runs the query and returns an iterator over its rows.
    pub fn query(&self, params: &[Value]) -> Result<Rows<'_>> {
        self.bind(params)?;

        Ok(Rows {
            statement: self,
            finished: false,
        })
    }

    /// Reads the first row through `map`; `None` when no rows match.
    pub fn query_row<T>(
        &self,
        params: &[Value],
        map: impl FnOnce(&Row<'_>) -> Result<T>,
    ) -> Result<Option<T>> {
        let mut rows = self.query(params)?;

        match rows.next() {
            Some(Ok(row)) => {
                let mapped = map(&row)?;
                rows.finish();

                Ok(Some(mapped))
            }
            Some(Err(error)) => Err(error),
            None => Ok(None),
        }
    }

    /// Steps a non-query statement to completion.
    pub(crate) fn run_to_completion(&self) -> Result<()> {
        loop {
            match ffi::step(&self.inner).map_err(Error::from)? {
                ffi::Step::Done => return Ok(()),
                // Row-producing statements in a batch are drained; their
                // values are simply not read.
                ffi::Step::Row => continue,
            }
        }
    }

    pub(crate) fn raw_column_type(&self, index: usize) -> ffi::ValueType {
        ffi::column_type(&self.inner, index)
    }

    pub(crate) fn raw_column_int64(&self, index: usize) -> i64 {
        ffi::column_int64(&self.inner, index)
    }

    pub(crate) fn raw_column_double(&self, index: usize) -> f64 {
        ffi::column_double(&self.inner, index)
    }

    pub(crate) fn raw_column_text(&self, index: usize) -> Option<String> {
        ffi::column_text(&self.inner, index)
    }

    pub(crate) fn raw_column_blob(&self, index: usize) -> Option<Vec<u8>> {
        ffi::column_blob(&self.inner, index)
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        ffi::finalize(&mut self.inner);
    }
}

/// Iterator over the rows of a query.
pub struct Rows<'statement> {
    statement: &'statement Statement<'statement>,
    finished: bool,
}

impl<'statement> Rows<'statement> {
    /// Stops iteration early, releasing the statement's step state.
    pub fn finish(&mut self) {
        self.finished = true;
    }
}

impl<'statement> Iterator for Rows<'statement> {
    type Item = Result<Row<'statement>>;

    fn next(&mut self) -> Option<Result<Row<'statement>>> {
        if self.finished {
            return None;
        }

        match ffi::step(&self.statement.inner) {
            Ok(ffi::Step::Row) => Some(Ok(Row {
                statement: self.statement,
            })),
            Ok(ffi::Step::Done) => {
                self.finished = true;
                None
            }
            Err(error) => {
                self.finished = true;
                Some(Err(Error::from(error)))
            }
        }
    }
}

/// One row of a query result, read by column index.
pub struct Row<'statement> {
    statement: &'statement Statement<'statement>,
}

impl Row<'_> {
    /// Reads column `index` as `T`; type mismatches report the stored type.
    pub fn get<T: FromSql>(&self, index: usize) -> Result<T> {
        let value = Value::read_column(self.statement, index)?;

        T::from_value(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Connection;

    fn seeded() -> Connection {
        let connection = Connection::open_in_memory().expect("memory db opens");
        let script = "CREATE TABLE rows_probe (id INTEGER PRIMARY KEY, name TEXT);
INSERT INTO rows_probe (name) VALUES ('alpha'), ('beta'), ('gamma');";

        connection.execute_batch(script).expect("seed works");

        connection
    }

    #[test]
    fn query_iterates_every_row() {
        let connection = seeded();

        let names: Vec<String> = connection
            .prepare("SELECT name FROM rows_probe ORDER BY id")
            .expect("prepare works")
            .query(&[])
            .expect("query runs")
            .map(|row| row.expect("row reads").get::<String>(0).expect("text"))
            .collect();

        assert_eq!(names, vec!["alpha", "beta", "gamma"]);
    }

    #[test]
    fn column_names_report_the_select_list() {
        let connection = seeded();
        let statement = connection
            .prepare("SELECT id, name FROM rows_probe")
            .expect("prepare works");

        assert_eq!(
            statement.column_names(),
            vec!["id".to_string(), "name".to_string()]
        );
    }

    #[test]
    fn wrong_parameter_count_fails_cleanly() {
        let connection = seeded();
        let statement = connection
            .prepare("SELECT name FROM rows_probe WHERE id = ?")
            .expect("prepare works");

        let error = statement
            .query(&[Value::Integer(1), Value::Integer(2)])
            .err()
            .expect("count mismatch must fail");

        assert!(matches!(error, Error::Sqlite(_)));
    }

    #[test]
    fn type_mismatch_reports_kinds() {
        let connection = seeded();

        let outcome = connection.query_row("SELECT name FROM rows_probe", &[], |row| {
            row.get::<i64>(0)
        });

        match outcome {
            Err(Error::FromSql { expected, found }) => {
                assert_eq!(expected, "integer");
                assert_eq!(found, "text");
            }
            other => panic!("expected a type mismatch, got {other:?}"),
        }
    }

    #[test]
    fn out_of_range_column_index_fails() {
        let connection = seeded();

        let outcome = connection.query_row("SELECT name FROM rows_probe", &[], |row| {
            row.get::<String>(4)
        });

        assert!(matches!(outcome, Err(Error::ColumnIndex { .. })));
    }
}
