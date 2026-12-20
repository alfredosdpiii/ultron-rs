//! Rattle-compatible monomorphic `JsonEncode` / `JsonDecode` traits and declarative macros.
//!
//! Unlike `serde`'s mutually recursive generic `Serialize`/`Serializer` traits (which Rattle's
//! proof generator does not support), every implementation here uses concrete [`JsonValue`]
//! conversion without generic trait recursion or procedural macros.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use crate::map::JsonMap;
use crate::parser::{JsonParseError, parse};
use crate::stringify::{stringify_exact, stringify_pretty};
use crate::value::{JsonNumber, JsonValue};

/// Typed decode error carrying the JSON path where decoding failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonDecodeError {
    pub path: String,
    pub message: String,
}

impl JsonDecodeError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            path: "$".to_string(),
            message: message.into(),
        }
    }

    pub fn at_field(self, field: &str) -> Self {
        let suffix = self.path.strip_prefix('$').unwrap_or(&self.path);
        Self {
            path: format!("$.{field}{suffix}"),
            message: self.message,
        }
    }

    pub fn at_index(self, index: usize) -> Self {
        let suffix = self.path.strip_prefix('$').unwrap_or(&self.path);
        Self {
            path: format!("$[{index}]{suffix}"),
            message: self.message,
        }
    }
}

impl fmt::Display for JsonDecodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} at {}", self.message, self.path)
    }
}

impl std::error::Error for JsonDecodeError {}

/// Combined parse-or-decode error returned by [`from_json_str`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonError {
    Parse(JsonParseError),
    Decode(JsonDecodeError),
}

impl fmt::Display for JsonError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(error) => write!(formatter, "{error}"),
            Self::Decode(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for JsonError {}

impl From<JsonParseError> for JsonError {
    fn from(error: JsonParseError) -> Self {
        Self::Parse(error)
    }
}

impl From<JsonDecodeError> for JsonError {
    fn from(error: JsonDecodeError) -> Self {
        Self::Decode(error)
    }
}

/// Converts a Rust value into a [`JsonValue`].
pub trait JsonEncode {
    fn to_json(&self) -> JsonValue;
}

/// Decodes a Rust value from a [`JsonValue`].
pub trait JsonDecode: Sized {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError>;
}

/// Serializes any [`JsonEncode`] value to a compact JSON string preserving 64-bit integers.
pub fn to_json_string<T: JsonEncode>(value: &T) -> String {
    stringify_exact(&value.to_json())
}

/// Serializes any [`JsonEncode`] value to a 2-space indented JSON string.
pub fn to_json_string_pretty<T: JsonEncode>(value: &T) -> String {
    stringify_pretty(&value.to_json())
}

/// Parses JSON text and decodes it into `T`.
pub fn from_json_str<T: JsonDecode>(text: &str) -> Result<T, JsonError> {
    let parsed = parse(text)?;
    Ok(T::from_json(&parsed)?)
}

/// Validates that `value` is a JSON object and returns its [`JsonMap`].
pub fn expect_object(value: &JsonValue) -> Result<&JsonMap, JsonDecodeError> {
    value
        .as_object()
        .ok_or_else(|| JsonDecodeError::new(format!("expected object, got {}", value.kind_name())))
}

/// Decodes a required field from `object`.
pub fn require_field<T: JsonDecode>(object: &JsonMap, field: &str) -> Result<T, JsonDecodeError> {
    let entry = object
        .get(field)
        .ok_or_else(|| JsonDecodeError::new(format!("missing required field '{field}'")))?;
    T::from_json(entry).map_err(|error| error.at_field(field))
}

/// Decodes an optional field from `object`, treating missing keys and `null` as `None`.
pub fn optional_field<T: JsonDecode>(
    object: &JsonMap,
    field: &str,
) -> Result<Option<T>, JsonDecodeError> {
    let Some(entry) = object.get(field) else {
        return Ok(None);
    };
    if entry.is_null() {
        return Ok(None);
    }
    T::from_json(entry)
        .map(Some)
        .map_err(|error| error.at_field(field))
}

/// Decodes an optional field from `object`, falling back to `default` when missing or `null`.
pub fn optional_field_or<T: JsonDecode>(
    object: &JsonMap,
    field: &str,
    default: T,
) -> Result<T, JsonDecodeError> {
    Ok(optional_field(object, field)?.unwrap_or(default))
}

impl JsonEncode for JsonValue {
    fn to_json(&self) -> JsonValue {
        self.clone()
    }
}

impl JsonDecode for JsonValue {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        Ok(value.clone())
    }
}

impl JsonEncode for JsonMap {
    fn to_json(&self) -> JsonValue {
        JsonValue::Object(self.clone())
    }
}

impl JsonDecode for JsonMap {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        expect_object(value).cloned()
    }
}

impl JsonEncode for bool {
    fn to_json(&self) -> JsonValue {
        JsonValue::Bool(*self)
    }
}

impl JsonDecode for bool {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        value.as_bool().ok_or_else(|| {
            JsonDecodeError::new(format!("expected boolean, got {}", value.kind_name()))
        })
    }
}

impl JsonEncode for String {
    fn to_json(&self) -> JsonValue {
        JsonValue::String(self.clone())
    }
}

impl JsonDecode for String {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        value.as_str().map(str::to_string).ok_or_else(|| {
            JsonDecodeError::new(format!("expected string, got {}", value.kind_name()))
        })
    }
}

impl JsonEncode for &str {
    fn to_json(&self) -> JsonValue {
        JsonValue::String((*self).to_string())
    }
}

impl<T: JsonEncode> JsonEncode for &T {
    fn to_json(&self) -> JsonValue {
        (*self).to_json()
    }
}

fn decode_signed<T: TryFrom<i64>>(
    value: &JsonValue,
    type_name: &str,
) -> Result<T, JsonDecodeError> {
    let raw = value.as_i64().ok_or_else(|| {
        JsonDecodeError::new(format!("expected integer, got {}", value.kind_name()))
    })?;
    T::try_from(raw).map_err(|_| {
        JsonDecodeError::new(format!("integer {raw} out of range for {type_name}"))
    })
}

fn decode_unsigned<T: TryFrom<u64>>(
    value: &JsonValue,
    type_name: &str,
) -> Result<T, JsonDecodeError> {
    let raw = value.as_u64().ok_or_else(|| {
        JsonDecodeError::new(format!(
            "expected non-negative integer, got {}",
            value.kind_name()
        ))
    })?;
    T::try_from(raw).map_err(|_| {
        JsonDecodeError::new(format!("integer {raw} out of range for {type_name}"))
    })
}

macro_rules! impl_signed_int_codec {
    ($($ty:ty),+ $(,)?) => {$(
        impl JsonEncode for $ty {
            fn to_json(&self) -> JsonValue {
                JsonValue::Number(JsonNumber::from_i64(*self as i64))
            }
        }

        impl JsonDecode for $ty {
            fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
                decode_signed(value, stringify!($ty))
            }
        }
    )+};
}

macro_rules! impl_unsigned_int_codec {
    ($($ty:ty),+ $(,)?) => {$(
        impl JsonEncode for $ty {
            fn to_json(&self) -> JsonValue {
                JsonValue::Number(JsonNumber::from_u64(*self as u64))
            }
        }

        impl JsonDecode for $ty {
            fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
                decode_unsigned(value, stringify!($ty))
            }
        }
    )+};
}

impl_signed_int_codec!(i8, i16, i32, i64, isize);
impl_unsigned_int_codec!(u8, u16, u32, u64, usize);

impl JsonEncode for f64 {
    fn to_json(&self) -> JsonValue {
        JsonValue::from(*self)
    }
}

impl JsonDecode for f64 {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        value.as_f64().ok_or_else(|| {
            JsonDecodeError::new(format!("expected number, got {}", value.kind_name()))
        })
    }
}

impl JsonEncode for f32 {
    fn to_json(&self) -> JsonValue {
        JsonValue::from(f64::from(*self))
    }
}

impl JsonDecode for f32 {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let number = f64::from_json(value)?;
        Ok(number as f32)
    }
}

impl<T: JsonEncode> JsonEncode for Option<T> {
    fn to_json(&self) -> JsonValue {
        match self {
            Some(inner) => inner.to_json(),
            None => JsonValue::Null,
        }
    }
}

impl<T: JsonDecode> JsonDecode for Option<T> {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        if value.is_null() {
            Ok(None)
        } else {
            T::from_json(value).map(Some)
        }
    }
}

impl<T: JsonEncode> JsonEncode for Vec<T> {
    fn to_json(&self) -> JsonValue {
        JsonValue::Array(self.iter().map(JsonEncode::to_json).collect())
    }
}

impl<T: JsonDecode> JsonDecode for Vec<T> {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let items = value.as_array().ok_or_else(|| {
            JsonDecodeError::new(format!("expected array, got {}", value.kind_name()))
        })?;

        let mut decoded = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let element = T::from_json(item).map_err(|error| error.at_index(index))?;
            decoded.push(element);
        }
        Ok(decoded)
    }
}

impl<T: JsonEncode> JsonEncode for BTreeMap<String, T> {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::with_capacity(self.len());
        for (key, value) in self {
            map.insert(key.clone(), value.to_json());
        }
        JsonValue::Object(map)
    }
}

impl<T: JsonDecode> JsonDecode for BTreeMap<String, T> {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let mut decoded = BTreeMap::new();
        for (key, entry) in object.iter() {
            let item = T::from_json(entry).map_err(|error| error.at_field(key))?;
            decoded.insert(key.clone(), item);
        }
        Ok(decoded)
    }
}

impl<T: JsonEncode> JsonEncode for HashMap<String, T> {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::with_capacity(self.len());
        for (key, value) in self {
            map.insert(key.clone(), value.to_json());
        }
        JsonValue::Object(map)
    }
}

impl<T: JsonDecode> JsonDecode for HashMap<String, T> {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let mut decoded = HashMap::with_capacity(object.len());
        for (key, entry) in object.iter() {
            let item = T::from_json(entry).map_err(|error| error.at_field(key))?;
            decoded.insert(key.clone(), item);
        }
        Ok(decoded)
    }
}

/// Builds a [`JsonValue::Object`] from key-value pairs without proc macros.
#[macro_export]
macro_rules! json_object {
    ($($key:expr => $value:expr),* $(,)?) => {{
        let mut map = $crate::JsonMap::new();
        $(
            map.insert(String::from($key), $crate::JsonEncode::to_json(&$value));
        )*
        $crate::JsonValue::Object(map)
    }};
}

/// Declarative replacement for `#[derive(Serialize, Deserialize)]` on plain structs.
///
/// Supports `required`, `optional` (`Option<T>`, skipped on encode when `None`), and
/// `default` (falls back to an expression when absent or `null`).
#[macro_export]
macro_rules! impl_json_struct {
    (
        $name:ident {
            $($kind:ident $field:ident : $json_key:literal $(= $default:expr)?),* $(,)?
        }
    ) => {
        impl $crate::JsonEncode for $name {
            fn to_json(&self) -> $crate::JsonValue {
                let mut map = $crate::JsonMap::new();
                $(
                    $crate::__impl_json_struct_encode!(map, self, $kind, $field, $json_key);
                )*
                $crate::JsonValue::Object(map)
            }
        }

        impl $crate::JsonDecode for $name {
            fn from_json(value: &$crate::JsonValue) -> Result<Self, $crate::JsonDecodeError> {
                let object = $crate::expect_object(value)?;
                Ok(Self {
                    $(
                        $field: $crate::__impl_json_struct_decode!(
                            object, $kind, $json_key $(, $default)?
                        )?,
                    )*
                })
            }
        }
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __impl_json_struct_encode {
    ($map:ident, $self:ident, required, $field:ident, $json_key:literal) => {
        $map.insert(String::from($json_key), $crate::JsonEncode::to_json(&$self.$field));
    };
    ($map:ident, $self:ident, optional, $field:ident, $json_key:literal) => {
        if let Some(ref inner) = $self.$field {
            $map.insert(String::from($json_key), $crate::JsonEncode::to_json(inner));
        }
    };
    ($map:ident, $self:ident, default, $field:ident, $json_key:literal) => {
        $map.insert(String::from($json_key), $crate::JsonEncode::to_json(&$self.$field));
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __impl_json_struct_decode {
    ($object:ident, required, $json_key:literal) => {
        $crate::require_field($object, $json_key)
    };
    ($object:ident, optional, $json_key:literal) => {
        $crate::optional_field($object, $json_key)
    };
    ($object:ident, default, $json_key:literal, $default:expr) => {
        $crate::optional_field_or($object, $json_key, $default)
    };
}

#[doc(hidden)]
pub fn decode_string_enum<T: Copy>(
    value: &JsonValue,
    enum_name: &str,
    table: &[(&str, T)],
) -> Result<T, JsonDecodeError> {
    let text = value.as_str().ok_or_else(|| {
        JsonDecodeError::new(format!(
            "expected string for {enum_name}, got {}",
            value.kind_name()
        ))
    })?;
    for &(wire, variant) in table {
        if wire == text {
            return Ok(variant);
        }
    }
    Err(JsonDecodeError::new(format!(
        "unknown {enum_name} variant '{text}'"
    )))
}

/// Declarative replacement for string-tagged unit enums (`#[serde(rename_all = ...)]`).
#[macro_export]
macro_rules! impl_json_string_enum {
    ($name:ident { $($variant:ident => $wire:literal),+ $(,)? }) => {
        impl $crate::JsonEncode for $name {
            fn to_json(&self) -> $crate::JsonValue {
                let wire = match self { $(Self::$variant => $wire,)+ };
                $crate::JsonValue::String(String::from(wire))
            }
        }

        impl $crate::JsonDecode for $name {
            fn from_json(value: &$crate::JsonValue) -> Result<Self, $crate::JsonDecodeError> {
                $crate::codec::decode_string_enum(
                    value,
                    stringify!($name),
                    &[$(($wire, Self::$variant),)+],
                )
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Role {
        User,
        Assistant,
        ToolResult,
    }

    impl_json_string_enum!(Role {
        User => "user",
        Assistant => "assistant",
        ToolResult => "toolResult",
    });

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct MessageHeader {
        role: Role,
        id: String,
        parent_id: Option<String>,
        retries: u32,
        tags: Vec<String>,
    }

    impl_json_struct!(MessageHeader {
        required role: "role",
        required id: "id",
        optional parent_id: "parentId",
        default retries: "retries" = 0,
        default tags: "tags" = Vec::new(),
    });

    #[test]
    fn struct_and_enum_round_trip() {
        let header = MessageHeader {
            role: Role::ToolResult,
            id: "msg_1".to_string(),
            parent_id: None,
            retries: 2,
            tags: vec!["fast".to_string()],
        };

        let encoded = to_json_string(&header);
        assert!(!encoded.contains("parentId"));
        let decoded: MessageHeader = from_json_str(&encoded).unwrap();
        assert_eq!(decoded, header);

        let minimal: MessageHeader =
            from_json_str(r#"{"role":"user","id":"msg_2"}"#).unwrap();
        assert_eq!(minimal.retries, 0);
        assert!(minimal.tags.is_empty());
        assert_eq!(minimal.parent_id, None);
    }

    #[test]
    fn decode_error_keeps_json_path() {
        let err = from_json_str::<MessageHeader>(
            r#"{"role":"user","id":"msg_3","tags":["ok", 42]}"#,
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "expected string, got number at $.tags[1]");
    }
}
