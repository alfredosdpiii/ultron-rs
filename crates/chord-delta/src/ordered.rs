//! Insertion-ordered map and set with order-preserving `shift_remove`, replacing `indexmap`.

use std::collections::HashMap;
use std::hash::Hash;

/// Insertion-ordered map with O(1) lookup and order-preserving removals.
#[derive(Debug, Clone)]
pub(crate) struct OrderedMap<K, V> {
    entries: Vec<(K, V)>,
    index: HashMap<K, usize>,
}

impl<K: Eq + Hash + Clone, V> OrderedMap<K, V> {
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
        }
    }

    pub(crate) fn insert(&mut self, key: K, value: V) -> Option<V> {
        if let Some(&slot) = self.index.get(&key) {
            return Some(std::mem::replace(&mut self.entries[slot].1, value));
        }
        let slot = self.entries.len();
        self.index.insert(key.clone(), slot);
        self.entries.push((key, value));
        None
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &K> {
        self.entries.iter().map(|(key, _)| key)
    }
}

impl<V> OrderedMap<String, V> {
    pub(crate) fn contains_key(&self, key: &str) -> bool {
        self.index.contains_key(key)
    }

    pub(crate) fn get(&self, key: &str) -> Option<&V> {
        let &slot = self.index.get(key)?;
        self.entries.get(slot).map(|(_, value)| value)
    }

    pub(crate) fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        let &slot = self.index.get(key)?;
        self.entries.get_mut(slot).map(|(_, value)| value)
    }

    pub(crate) fn shift_remove(&mut self, key: &str) -> Option<V> {
        let slot = self.index.remove(key)?;
        let (_, removed) = self.entries.remove(slot);
        for (updated, (entry_key, _)) in self.entries.iter().enumerate().skip(slot) {
            self.index.insert(entry_key.clone(), updated);
        }
        Some(removed)
    }
}

impl<V> OrderedMap<usize, V> {
    pub(crate) fn contains_key(&self, key: &usize) -> bool {
        self.index.contains_key(key)
    }

    pub(crate) fn get(&self, key: &usize) -> Option<&V> {
        let &slot = self.index.get(key)?;
        self.entries.get(slot).map(|(_, value)| value)
    }

    pub(crate) fn get_mut(&mut self, key: &usize) -> Option<&mut V> {
        let &slot = self.index.get(key)?;
        self.entries.get_mut(slot).map(|(_, value)| value)
    }

    pub(crate) fn shift_remove(&mut self, key: &usize) -> Option<V> {
        let slot = self.index.remove(key)?;
        let (_, removed) = self.entries.remove(slot);
        for (updated, (entry_key, _)) in self.entries.iter().enumerate().skip(slot) {
            self.index.insert(*entry_key, updated);
        }
        Some(removed)
    }
}

impl<'a, K, V> IntoIterator for &'a OrderedMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = std::iter::Map<std::slice::Iter<'a, (K, V)>, fn(&'a (K, V)) -> (&'a K, &'a V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter().map(|(key, value)| (key, value))
    }
}

/// Insertion-ordered set with O(1) membership checks and order-preserving removals.
#[derive(Debug, Clone)]
pub(crate) struct OrderedSet<K> {
    map: OrderedMap<K, ()>,
}

impl<K: Eq + Hash + Clone> OrderedSet<K> {
    pub(crate) fn new() -> Self {
        Self {
            map: OrderedMap::new(),
        }
    }

    pub(crate) fn insert(&mut self, key: K) -> bool {
        self.map.insert(key, ()).is_none()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &K> {
        self.map.keys()
    }
}

impl OrderedSet<String> {
    pub(crate) fn contains(&self, key: &str) -> bool {
        self.map.contains_key(key)
    }

    pub(crate) fn shift_remove(&mut self, key: &str) -> bool {
        self.map.shift_remove(key).is_some()
    }
}

impl<'a, K> IntoIterator for &'a OrderedSet<K> {
    type Item = &'a K;
    type IntoIter = std::iter::Map<std::slice::Iter<'a, (K, ())>, fn(&'a (K, ())) -> &'a K>;

    fn into_iter(self) -> Self::IntoIter {
        self.map.entries.iter().map(|(key, _)| key)
    }
}
