//! Shared RAII temp-directory guard and JSON helpers for integration tests.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use ultron_json::{JsonMap, JsonValue};

#[allow(unused_macros)]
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
        ::ultron_json::JsonValue::Array(json!(@array [] $($tt)+))
    };

    ({}) => {
        ::ultron_json::JsonValue::Object(::ultron_json::JsonMap::new())
    };

    ({ $($tt:tt)+ }) => {
        ::ultron_json::JsonValue::Object({
            let mut map = ::ultron_json::JsonMap::new();
            json!(@object map () ($($tt)+) ($($tt)+));
            map
        })
    };

    ($other:expr) => {
        ::ultron_json::JsonEncode::to_json(&($other))
    };

    (@array [$($elems:expr,)*]) => {
        vec![$($elems,)*]
    };

    (@array [$($elems:expr),*]) => {
        vec![$($elems),*]
    };

    (@array [$($elems:expr,)*] null $($rest:tt)*) => {
        json!(@array [$($elems,)* json!(null)] $($rest)*)
    };

    (@array [$($elems:expr,)*] true $($rest:tt)*) => {
        json!(@array [$($elems,)* json!(true)] $($rest)*)
    };

    (@array [$($elems:expr,)*] false $($rest:tt)*) => {
        json!(@array [$($elems,)* json!(false)] $($rest)*)
    };

    (@array [$($elems:expr,)*] [$($array:tt)*] $($rest:tt)*) => {
        json!(@array [$($elems,)* json!([$($array)*])] $($rest)*)
    };

    (@array [$($elems:expr,)*] {$($map:tt)*} $($rest:tt)*) => {
        json!(@array [$($elems,)* json!({$($map)*})] $($rest)*)
    };

    (@array [$($elems:expr,)*] $next:expr, $($rest:tt)*) => {
        json!(@array [$($elems,)* json!($next),] $($rest)*)
    };

    (@array [$($elems:expr,)*] $last:expr) => {
        json!(@array [$($elems,)* json!($last)])
    };

    (@array [$($elems:expr),*] , $($rest:tt)*) => {
        json!(@array [$($elems,)*] $($rest)*)
    };

    (@object $map:ident () () ()) => {};

    (@object $map:ident ($($key:tt)+) (: null $($rest:tt)*) $copy:tt) => {
        $map.insert(::std::string::String::from($($key)+), json!(null));
        json!(@object $map () ($($rest)*) ($($rest)*));
    };

    (@object $map:ident ($($key:tt)+) (: true $($rest:tt)*) $copy:tt) => {
        $map.insert(::std::string::String::from($($key)+), json!(true));
        json!(@object $map () ($($rest)*) ($($rest)*));
    };

    (@object $map:ident ($($key:tt)+) (: false $($rest:tt)*) $copy:tt) => {
        $map.insert(::std::string::String::from($($key)+), json!(false));
        json!(@object $map () ($($rest)*) ($($rest)*));
    };

    (@object $map:ident ($($key:tt)+) (: [$($array:tt)*] $($rest:tt)*) $copy:tt) => {
        $map.insert(::std::string::String::from($($key)+), json!([$($array)*]));
        json!(@object $map () ($($rest)*) ($($rest)*));
    };

    (@object $map:ident ($($key:tt)+) (: {$($inner:tt)*} $($rest:tt)*) $copy:tt) => {
        $map.insert(::std::string::String::from($($key)+), json!({$($inner)*}));
        json!(@object $map () ($($rest)*) ($($rest)*));
    };

    (@object $map:ident ($($key:tt)+) (: $value:expr , $($rest:tt)*) $copy:tt) => {
        $map.insert(::std::string::String::from($($key)+), json!($value));
        json!(@object $map () ($($rest)*) ($($rest)*));
    };

    (@object $map:ident ($($key:tt)+) (: $value:expr) $copy:tt) => {
        $map.insert(::std::string::String::from($($key)+), json!($value));
    };

    (@object $map:ident () (, $($rest:tt)*) $copy:tt) => {
        json!(@object $map () ($($rest)*) ($($rest)*));
    };

    (@object $map:ident ($($key:tt)*) ($tt:tt $($rest:tt)*) $copy:tt) => {
        json!(@object $map ($($key)* $tt) ($($rest)*) ($($rest)*));
    };
}

static NULL: JsonValue = JsonValue::Null;

/// Convenience indexing, JSON-pointer lookup, and mutation for dynamic JSON values.
#[allow(dead_code)]
pub trait JsonExt {
    fn at(&self, key: &str) -> &JsonValue;
    fn idx(&self, index: usize) -> &JsonValue;
    fn set(&mut self, key: &str, value: JsonValue);
    fn pointer(&self, path: &str) -> Option<&JsonValue>;
}

impl JsonExt for JsonValue {
    fn at(&self, key: &str) -> &JsonValue {
        self.get(key).unwrap_or(&NULL)
    }

    fn idx(&self, index: usize) -> &JsonValue {
        self.get_index(index).unwrap_or(&NULL)
    }

    fn set(&mut self, key: &str, value: JsonValue) {
        if let Some(map) = self.as_object_mut() {
            map.insert(key.to_string(), value);
        }
    }

    fn pointer(&self, path: &str) -> Option<&JsonValue> {
        if path.is_empty() {
            return Some(self);
        }
        let rest = path.strip_prefix('/')?;
        let mut current = self;
        for raw in rest.split('/') {
            let token = raw.replace("~1", "/").replace("~0", "~");
            current = match current {
                JsonValue::Object(map) => map.get(&token)?,
                JsonValue::Array(arr) => arr.get(token.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(current)
    }
}

impl JsonExt for JsonMap {
    fn at(&self, key: &str) -> &JsonValue {
        self.get(key).unwrap_or(&NULL)
    }

    fn idx(&self, _index: usize) -> &JsonValue {
        &NULL
    }

    fn set(&mut self, key: &str, value: JsonValue) {
        self.insert(key.to_string(), value);
    }

    fn pointer(&self, path: &str) -> Option<&JsonValue> {
        let rest = path.strip_prefix('/')?;
        let mut segments = rest.split('/');
        let first = segments.next()?.replace("~1", "/").replace("~0", "~");
        let mut current = self.get(&first)?;
        for raw in segments {
            let token = raw.replace("~1", "/").replace("~0", "~");
            current = match current {
                JsonValue::Object(map) => map.get(&token)?,
                JsonValue::Array(arr) => arr.get(token.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(current)
    }
}

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

#[allow(dead_code)]
pub struct TempDir(PathBuf);

#[allow(dead_code)]
impl TempDir {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[allow(dead_code)]
pub fn tempdir() -> std::io::Result<TempDir> {
    tempdir_in(std::env::temp_dir())
}

#[allow(dead_code)]
pub fn tempdir_in(base: impl AsRef<Path>) -> std::io::Result<TempDir> {
    tempdir_with_prefix(base, "daemon-it-")
}

#[allow(dead_code)]
pub fn tempdir_with_prefix(base: impl AsRef<Path>, prefix: &str) -> std::io::Result<TempDir> {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let path = base
        .as_ref()
        .join(format!("{prefix}{}-{id}", std::process::id()));
    std::fs::create_dir_all(&path)?;
    Ok(TempDir(path))
}
