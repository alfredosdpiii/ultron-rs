//! Insertion-ordered JSON object map with O(1) key lookup and zero external dependencies.

use std::collections::HashMap;

use crate::value::JsonValue;

/// Deterministic insertion-ordered string-to-[`JsonValue`] map.
///
/// Updates to an existing key preserve its original position, while removals shift
/// subsequent entries to keep insertion order intact.
#[derive(Debug, Clone, Default)]
pub struct JsonMap {
    entries: Vec<(String, JsonValue)>,
    index: HashMap<String, usize>,
}

impl JsonMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
            index: HashMap::with_capacity(capacity),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.index.contains_key(key)
    }

    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        let &slot = self.index.get(key)?;
        self.entries.get(slot).map(|(_, value)| value)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut JsonValue> {
        let &slot = self.index.get(key)?;
        self.entries.get_mut(slot).map(|(_, value)| value)
    }

    /// Inserts or replaces `key`, preserving original slot position on replacement.
    pub fn insert(&mut self, key: String, value: JsonValue) -> Option<JsonValue> {
        if let Some(&slot) = self.index.get(&key) {
            let previous = std::mem::replace(&mut self.entries[slot].1, value);
            return Some(previous);
        }

        let slot = self.entries.len();
        self.index.insert(key.clone(), slot);
        self.entries.push((key, value));
        None
    }

    /// Removes `key` while preserving the relative insertion order of all other entries.
    pub fn remove(&mut self, key: &str) -> Option<JsonValue> {
        let slot = self.index.remove(key)?;
        let (_, removed) = self.entries.remove(slot);

        for (updated_slot, (entry_key, _)) in self.entries.iter().enumerate().skip(slot) {
            self.index.insert(entry_key.clone(), updated_slot);
        }

        Some(removed)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &JsonValue)> {
        self.entries.iter().map(|(key, value)| (key, value))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&String, &mut JsonValue)> {
        self.entries.iter_mut().map(|(key, value)| (&*key, value))
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.entries.iter().map(|(key, _)| key)
    }

    pub fn values(&self) -> impl Iterator<Item = &JsonValue> {
        self.entries.iter().map(|(_, value)| value)
    }
}

impl PartialEq for JsonMap {
    fn eq(&self, other: &Self) -> bool {
        if self.len() != other.len() {
            return false;
        }
        self.entries
            .iter()
            .all(|(key, value)| other.get(key) == Some(value))
    }
}

impl IntoIterator for JsonMap {
    type Item = (String, JsonValue);
    type IntoIter = std::vec::IntoIter<(String, JsonValue)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<'a> IntoIterator for &'a JsonMap {
    type Item = (&'a String, &'a JsonValue);
    type IntoIter = std::iter::Map<
        std::slice::Iter<'a, (String, JsonValue)>,
        fn(&'a (String, JsonValue)) -> (&'a String, &'a JsonValue),
    >;

    fn into_iter(self) -> Self::IntoIter {
        fn split_entry(entry: &(String, JsonValue)) -> (&String, &JsonValue) {
            (&entry.0, &entry.1)
        }
        self.entries.iter().map(split_entry)
    }
}

impl FromIterator<(String, JsonValue)> for JsonMap {
    fn from_iter<T: IntoIterator<Item = (String, JsonValue)>>(iter: T) -> Self {
        let mut map = Self::new();
        for (key, value) in iter {
            map.insert(key, value);
        }
        map
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_insertion_order() {
        let mut map = JsonMap::new();
        map.insert("first".to_string(), JsonValue::from(1));
        map.insert("second".to_string(), JsonValue::from(2));
        map.insert("third".to_string(), JsonValue::from(3));
        assert_eq!(map.insert("second".to_string(), JsonValue::from(20)), Some(JsonValue::from(2)));

        let keys: Vec<&str> = map.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["first", "second", "third"]);
        assert_eq!(map.get("second"), Some(&JsonValue::from(20)));

        assert_eq!(map.remove("first"), Some(JsonValue::from(1)));
        let remaining: Vec<&str> = map.keys().map(String::as_str).collect();
        assert_eq!(remaining, vec!["second", "third"]);
        assert_eq!(map.get("third"), Some(&JsonValue::from(3)));
    }
}
