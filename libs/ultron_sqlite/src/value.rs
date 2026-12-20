//! Dynamically typed SQL values and the [`FromSql`] conversion trait.

use crate::error::Error;
use crate::statement::Statement;
use sqlite_shim::ValueType;

/// A value bound into a statement or read from a column.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl From<i64> for Value {
    fn from(input: i64) -> Value {
        Value::Integer(input)
    }
}

impl From<i32> for Value {
    fn from(input: i32) -> Value {
        Value::Integer(input as i64)
    }
}

impl From<u32> for Value {
    fn from(input: u32) -> Value {
        Value::Integer(input as i64)
    }
}

impl From<f64> for Value {
    fn from(input: f64) -> Value {
        Value::Real(input)
    }
}

impl From<bool> for Value {
    fn from(input: bool) -> Value {
        Value::Integer(input as i64)
    }
}

impl From<&str> for Value {
    fn from(input: &str) -> Value {
        Value::Text(input.to_string())
    }
}

impl From<String> for Value {
    fn from(input: String) -> Value {
        Value::Text(input)
    }
}

impl From<&String> for Value {
    fn from(input: &String) -> Value {
        Value::Text(input.clone())
    }
}

impl From<Vec<u8>> for Value {
    fn from(input: Vec<u8>) -> Value {
        Value::Blob(input)
    }
}

impl From<&[u8]> for Value {
    fn from(input: &[u8]) -> Value {
        Value::Blob(input.to_vec())
    }
}

impl<T> From<Option<T>> for Value
where
    T: Into<Value>,
{
    fn from(input: Option<T>) -> Value {
        match input {
            Some(inner) => inner.into(),
            None => Value::Null,
        }
    }
}

/// Types that can be read out of a SQL column.
pub trait FromSql: Sized {
    /// Converts a materialized column value; `Err` reports the column
    /// index and the mismatch when the stored type does not fit.
    fn from_value(value: Value) -> Result<Self, Error>;
}

impl FromSql for Value {
    fn from_value(value: Value) -> Result<Value, Error> {
        Ok(value)
    }
}

impl FromSql for i64 {
    fn from_value(value: Value) -> Result<i64, Error> {
        match value {
            Value::Integer(number) => Ok(number),
            other => Err(Error::FromSql {
                expected: "integer",
                found: other.type_name(),
            }),
        }
    }
}

impl FromSql for i32 {
    fn from_value(value: Value) -> Result<i32, Error> {
        let wide = i64::from_value(value)?;

        i32::try_from(wide).map_err(|_| Error::FromSql {
            expected: "32-bit integer",
            found: "out-of-range integer",
        })
    }
}

impl FromSql for f64 {
    fn from_value(value: Value) -> Result<f64, Error> {
        match value {
            Value::Real(number) => Ok(number),
            Value::Integer(number) => Ok(number as f64),
            other => Err(Error::FromSql {
                expected: "real",
                found: other.type_name(),
            }),
        }
    }
}

impl FromSql for String {
    fn from_value(value: Value) -> Result<String, Error> {
        match value {
            Value::Text(text) => Ok(text),
            Value::Blob(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
            other => Err(Error::FromSql {
                expected: "text",
                found: other.type_name(),
            }),
        }
    }
}

impl FromSql for Vec<u8> {
    fn from_value(value: Value) -> Result<Vec<u8>, Error> {
        match value {
            Value::Blob(bytes) => Ok(bytes),
            Value::Text(text) => Ok(text.into_bytes()),
            other => Err(Error::FromSql {
                expected: "blob",
                found: other.type_name(),
            }),
        }
    }
}

impl FromSql for bool {
    fn from_value(value: Value) -> Result<bool, Error> {
        let number = i64::from_value(value)?;

        match number {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::FromSql {
                expected: "boolean 0 or 1",
                found: "non-boolean integer",
            }),
        }
    }
}

impl<T> FromSql for Option<T>
where
    T: FromSql,
{
    fn from_value(value: Value) -> Result<Option<T>, Error> {
        match value {
            Value::Null => Ok(None),
            inner => T::from_value(inner).map(Some),
        }
    }
}

impl Value {
    /// A human-readable tag for mismatch diagnostics.
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Integer(_) => "integer",
            Value::Real(_) => "real",
            Value::Text(_) => "text",
            Value::Blob(_) => "blob",
        }
    }

    /// Materializes column `index` of the statement's current row.
    pub(crate) fn read_column(statement: &Statement<'_>, index: usize) -> Result<Value, Error> {
        let column_count = statement.column_count();
        if index >= column_count {
            return Err(Error::ColumnIndex {
                index,
                column_count,
            });
        }

        Ok(match statement.raw_column_type(index) {
            ValueType::Null => Value::Null,
            ValueType::Integer => Value::Integer(statement.raw_column_int64(index)),
            ValueType::Real => Value::Real(statement.raw_column_double(index)),
            ValueType::Text => Value::Text(statement.raw_column_text(index).unwrap_or_default()),
            ValueType::Blob => {
                Value::Blob(statement.raw_column_blob(index).unwrap_or_default())
            }
        })
    }
}
