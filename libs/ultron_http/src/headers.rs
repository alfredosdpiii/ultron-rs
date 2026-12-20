//! Ordered, multi-value, case-insensitive header list.

/// Header names keep their original casing; lookups compare ASCII
/// case-insensitively, as HTTP requires.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HeaderMap {
    entries: Vec<(String, String)>,
}

impl HeaderMap {
    pub fn new() -> HeaderMap {
        HeaderMap {
            entries: Vec::new(),
        }
    }

    /// Replaces every entry named `name` with a single value.
    pub fn insert(&mut self, name: &str, value: &str) {
        self.remove(name);
        self.append(name, value);
    }

    /// Adds another value under `name`, keeping any existing ones.
    pub fn append(&mut self, name: &str, value: &str) {
        self.entries.push((name.to_string(), value.to_string()));
    }

    /// The first value stored under `name`.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(stored, _)| stored.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Every value stored under `name`, in arrival order.
    pub fn get_all(&self, name: &str) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|(stored, _)| stored.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
            .collect()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Drops every entry named `name`; true when at least one went.
    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|(stored, _)| !stored.eq_ignore_ascii_case(name));

        before != self.entries.len()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookups_ignore_case() {
        let mut headers = HeaderMap::new();
        headers.insert("Content-Type", "text/event-stream");

        assert_eq!(headers.get("content-type"), Some("text/event-stream"));
        assert!(headers.contains("CONTENT-TYPE"));
    }

    #[test]
    fn append_keeps_both_values() {
        let mut headers = HeaderMap::new();
        headers.append("Set-Cookie", "a=1");
        headers.append("set-cookie", "b=2");

        assert_eq!(headers.get_all("Set-Cookie"), vec!["a=1", "b=2"]);
        assert_eq!(headers.len(), 2);
    }

    #[test]
    fn insert_replaces_all() {
        let mut headers = HeaderMap::new();
        headers.append("Accept", "text/html");
        headers.append("accept", "application/json");
        headers.insert("ACCEPT", "*/*");

        assert_eq!(headers.get_all("accept"), vec!["*/*"]);
    }

    #[test]
    fn remove_drops_named_entries() {
        let mut headers = HeaderMap::new();
        headers.append("X-A", "1");
        headers.append("X-B", "2");

        assert!(headers.remove("x-a"));
        assert_eq!(headers.get("X-A"), None);
        assert!(!headers.remove("x-a"));
    }
}
