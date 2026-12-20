//! Shared test helpers for `ultron-review` integration tests: RAII temporary directories and
//! race-free executable script installation.
#![allow(dead_code, reason = "shared test helper used across integration test modules")]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// RAII temporary directory removed when dropped.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(prefix: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("{prefix}-{pid}-{id}"));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Drop-in replacement for `tempfile::tempdir()`.
pub fn tempdir() -> std::io::Result<TempDir> {
    let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let path = std::env::temp_dir().join(format!("ultron-review-test-{pid}-{id}"));
    std::fs::create_dir_all(&path)?;
    Ok(TempDir { path })
}

/// Drop-in replacement for `tempfile::TempDir::new()`.
pub fn tempdir_in(parent: &Path) -> std::io::Result<TempDir> {
    let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let path = parent.join(format!("ultron-review-test-{pid}-{id}"));
    std::fs::create_dir_all(&path)?;
    Ok(TempDir { path })
}

/// Create (or replace, by rename) the executable `path` (mode 0755) holding `text`, without
/// holding a write descriptor in this process (avoids ETXTBSY under parallel test forks).
pub fn install(path: &Path, text: &str) {
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            r#"cat > "$1.part" && chmod 755 "$1.part" && mv -f "$1.part" "$1""#,
            "sh",
        ])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("sh starts");
    let mut stdin = child.stdin.take().expect("stdin");
    stdin.write_all(text.as_bytes()).expect("the script reaches sh");
    drop(stdin);
    let status = child.wait().expect("sh ends");
    assert!(status.success(), "writing {} failed: {status}", path.display());
}

/// Drop-in replacement for `serde_json::from_value` in integration tests.
pub fn from_value<T: ultron_json::JsonDecode>(
    value: ultron_json::JsonValue,
) -> Result<T, ultron_json::JsonDecodeError> {
    T::from_json(&value)
}

/// Drop-in replacement for `serde_json::to_value` in integration tests.
pub fn to_value<T: ultron_json::JsonEncode>(
    value: T,
) -> Result<ultron_json::JsonValue, std::convert::Infallible> {
    Ok(value.to_json())
}

static NULL_VALUE: ultron_json::JsonValue = ultron_json::JsonValue::Null;

/// Borrowed `JsonValue` view that supports ergonomic `PartialEq` against primitives and `JsonValue` in tests.
pub struct JsonRef<'a>(pub &'a ultron_json::JsonValue);

impl<'a> JsonRef<'a> {
    pub fn as_str(&self) -> Option<&'a str> {
        self.0.as_str()
    }

    pub fn as_array(&self) -> Option<&'a Vec<ultron_json::JsonValue>> {
        self.0.as_array()
    }

    pub fn as_object(&self) -> Option<&'a ultron_json::JsonMap> {
        self.0.as_object()
    }

    pub fn k(&self, key: &str) -> JsonRef<'a> {
        JsonRef(self.0.get(key).unwrap_or(&NULL_VALUE))
    }

    pub fn i(&self, index: usize) -> JsonRef<'a> {
        JsonRef(self.0.get_index(index).unwrap_or(&NULL_VALUE))
    }
}

impl<'a> std::ops::Deref for JsonRef<'a> {
    type Target = ultron_json::JsonValue;

    fn deref(&self) -> &Self::Target {
        self.0
    }
}

impl std::fmt::Debug for JsonRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&ultron_json::stringify_exact(self.0))
    }
}

impl std::fmt::Display for JsonRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&ultron_json::stringify_exact(self.0))
    }
}

impl PartialEq for JsonRef<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl PartialEq<ultron_json::JsonValue> for JsonRef<'_> {
    fn eq(&self, other: &ultron_json::JsonValue) -> bool {
        self.0 == other
    }
}

impl PartialEq<JsonRef<'_>> for ultron_json::JsonValue {
    fn eq(&self, other: &JsonRef<'_>) -> bool {
        self == other.0
    }
}

impl PartialEq<&ultron_json::JsonValue> for JsonRef<'_> {
    fn eq(&self, other: &&ultron_json::JsonValue) -> bool {
        self.0 == *other
    }
}

impl PartialEq<str> for JsonRef<'_> {
    fn eq(&self, other: &str) -> bool {
        self.0.as_str() == Some(other)
    }
}

impl PartialEq<&str> for JsonRef<'_> {
    fn eq(&self, other: &&str) -> bool {
        self.0.as_str() == Some(*other)
    }
}

impl PartialEq<String> for JsonRef<'_> {
    fn eq(&self, other: &String) -> bool {
        self.0.as_str() == Some(other.as_str())
    }
}

impl PartialEq<JsonRef<'_>> for String {
    fn eq(&self, other: &JsonRef<'_>) -> bool {
        other.0.as_str() == Some(self.as_str())
    }
}

impl PartialEq<JsonRef<'_>> for &str {
    fn eq(&self, other: &JsonRef<'_>) -> bool {
        other.0.as_str() == Some(*self)
    }
}

impl PartialEq<bool> for JsonRef<'_> {
    fn eq(&self, other: &bool) -> bool {
        self.0.as_bool() == Some(*other)
    }
}

impl PartialEq<i64> for JsonRef<'_> {
    fn eq(&self, other: &i64) -> bool {
        self.0.as_i64() == Some(*other)
    }
}

impl PartialEq<i32> for JsonRef<'_> {
    fn eq(&self, other: &i32) -> bool {
        self.0.as_i64() == Some(i64::from(*other))
    }
}

impl PartialEq<u64> for JsonRef<'_> {
    fn eq(&self, other: &u64) -> bool {
        self.0.as_u64() == Some(*other)
    }
}

impl PartialEq<usize> for JsonRef<'_> {
    fn eq(&self, other: &usize) -> bool {
        self.0.as_u64() == Some(*other as u64)
    }
}

impl PartialEq<f64> for JsonRef<'_> {
    fn eq(&self, other: &f64) -> bool {
        self.0.as_f64() == Some(*other)
    }
}

impl ultron_json::JsonEncode for JsonRef<'_> {
    fn to_json(&self) -> ultron_json::JsonValue {
        self.0.clone()
    }
}

/// Ergonomic indexing helpers for `ultron_json::JsonValue` and `JsonMap` in integration tests.
pub trait JsonIndexExt {
    fn k(&self, key: &str) -> JsonRef<'_>;
    fn i(&self, index: usize) -> JsonRef<'_>;
    fn set(&mut self, key: &str, value: ultron_json::JsonValue);
}

impl JsonIndexExt for ultron_json::JsonValue {
    fn k(&self, key: &str) -> JsonRef<'_> {
        JsonRef(self.get(key).unwrap_or(&NULL_VALUE))
    }

    fn i(&self, index: usize) -> JsonRef<'_> {
        JsonRef(self.get_index(index).unwrap_or(&NULL_VALUE))
    }

    fn set(&mut self, key: &str, value: ultron_json::JsonValue) {
        if let ultron_json::JsonValue::Object(map) = self {
            map.insert(key.to_string(), value);
        }
    }
}

impl JsonIndexExt for ultron_json::JsonMap {
    fn k(&self, key: &str) -> JsonRef<'_> {
        JsonRef(self.get(key).unwrap_or(&NULL_VALUE))
    }

    fn i(&self, _index: usize) -> JsonRef<'_> {
        JsonRef(&NULL_VALUE)
    }

    fn set(&mut self, key: &str, value: ultron_json::JsonValue) {
        self.insert(key.to_string(), value);
    }
}

/// Declarative `json!` builder producing [`ultron_json::JsonValue`] for integration tests.
macro_rules! json {
    (null) => {
        ::ultron_json::JsonValue::Null
    };

    (true) => {
        ::ultron_json::JsonValue::Bool(true)
    };

    (false) => {
        ::ultron_json::JsonValue::Bool(false)
    };

    ([]) => {
        ::ultron_json::JsonValue::Array(::std::vec::Vec::new())
    };

    ([ $($tt:tt)+ ]) => {
        ::ultron_json::JsonValue::Array(json_array!([] $($tt)+))
    };

    ({}) => {
        ::ultron_json::JsonValue::Object(::ultron_json::JsonMap::new())
    };

    ({ $($tt:tt)+ }) => {
        ::ultron_json::JsonValue::Object({
            let mut map = ::ultron_json::JsonMap::new();
            json_object!(map () $($tt)+);
            map
        })
    };

    ($other:expr) => {
        ::ultron_json::JsonEncode::to_json(&($other))
    };
}

macro_rules! json_array {
    ([ $($elems:expr,)* ]) => {
        vec![ $($elems,)* ]
    };

    ([ $($elems:expr),* ]) => {
        vec![ $($elems),* ]
    };

    ([ $($elems:expr,)* ] null $($rest:tt)*) => {
        json_array!([ $($elems,)* json!(null) ] $($rest)*)
    };

    ([ $($elems:expr,)* ] [ $($array:tt)* ] $($rest:tt)*) => {
        json_array!([ $($elems,)* json!([ $($array)* ]) ] $($rest)*)
    };

    ([ $($elems:expr,)* ] { $($object:tt)* } $($rest:tt)*) => {
        json_array!([ $($elems,)* json!({ $($object)* }) ] $($rest)*)
    };

    ([ $($elems:expr,)* ] $next:expr, $($rest:tt)*) => {
        json_array!([ $($elems,)* json!($next), ] $($rest)*)
    };

    ([ $($elems:expr,)* ] $last:expr) => {
        json_array!([ $($elems,)* json!($last) ])
    };

    ([ $($elems:expr),* ] , $($rest:tt)*) => {
        json_array!([ $($elems,)* ] $($rest)*)
    };
}

macro_rules! json_object {
    ($map:ident () ) => {};

    ($map:ident (,) ) => {};

    ($map:ident (,) , $($rest:tt)*) => {
        json_object!($map () $($rest)*);
    };

    ($map:ident ($($key:tt)+) : null $($rest:tt)*) => {
        $map.insert(::std::string::String::from($($key)+), json!(null));
        json_object!($map (,) $($rest)*);
    };

    ($map:ident ($($key:tt)+) : true $($rest:tt)*) => {
        $map.insert(::std::string::String::from($($key)+), json!(true));
        json_object!($map (,) $($rest)*);
    };

    ($map:ident ($($key:tt)+) : false $($rest:tt)*) => {
        $map.insert(::std::string::String::from($($key)+), json!(false));
        json_object!($map (,) $($rest)*);
    };

    ($map:ident ($($key:tt)+) : [ $($array:tt)* ] $($rest:tt)*) => {
        $map.insert(::std::string::String::from($($key)+), json!([ $($array)* ]));
        json_object!($map (,) $($rest)*);
    };

    ($map:ident ($($key:tt)+) : { $($object:tt)* } $($rest:tt)*) => {
        $map.insert(::std::string::String::from($($key)+), json!({ $($object)* }));
        json_object!($map (,) $($rest)*);
    };

    ($map:ident ($($key:tt)+) : $val:expr , $($rest:tt)*) => {
        $map.insert(::std::string::String::from($($key)+), json!($val));
        json_object!($map () $($rest)*);
    };

    ($map:ident ($($key:tt)+) : $val:expr) => {
        $map.insert(::std::string::String::from($($key)+), json!($val));
    };

    ($map:ident ($($key:tt)*) $next:tt $($rest:tt)*) => {
        json_object!($map ($($key)* $next) $($rest)*);
    };
}
