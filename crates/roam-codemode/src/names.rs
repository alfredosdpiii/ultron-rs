//! Tool identifier normalization and lookup matching upstream `packages/codemode/src/names.ts`.

/// Converts a tool name into a valid JavaScript identifier by replacing invalid characters with `_`.
pub fn to_codemode_identifier(name: &str) -> String {
    let mut identifier = String::with_capacity(name.len());
    for ch in name.chars() {
        let valid = if identifier.is_empty() {
            ch.is_ascii_alphabetic() || ch == '_' || ch == '$'
        } else {
            ch.is_ascii_alphanumeric() || ch == '_' || ch == '$'
        };
        identifier.push(if valid { ch } else { '_' });
    }
    if identifier.is_empty() {
        "_".to_owned()
    } else {
        identifier
    }
}

/// Normalizes a name for case- and punctuation-insensitive comparison (`Delete-File` == `delete_file` == `deleteFile`).
pub fn comparable_name(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Resolves a tool by exact name first, otherwise by unique `comparable_name` match.
pub fn find_tool_named<'a, T>(tools: &'a [T], name: &str, get_name: impl Fn(&T) -> &str) -> Option<&'a T> {
    if let Some(exact) = tools.iter().find(|t| get_name(t) == name) {
        return Some(exact);
    }
    let wanted = comparable_name(name);
    let mut matched: Option<&'a T> = None;
    for tool in tools {
        if comparable_name(get_name(tool)) == wanted {
            if matched.is_some() {
                return None;
            }
            matched = Some(tool);
        }
    }
    matched
}

/// Returns the longest pending namespace prefix such that `name` starts with `<namespace>__`.
pub fn pending_namespace_of<'a>(name: &str, namespaces: &'a [String]) -> Option<&'a str> {
    let mut best: Option<&'a str> = None;
    for ns in namespaces {
        if let Some(rest) = name.strip_prefix(ns.as_str())
            && rest.starts_with("__")
            && best.is_none_or(|prev| ns.len() > prev.len())
        {
            best = Some(ns.as_str());
        }
    }
    best
}
