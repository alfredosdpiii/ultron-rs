//! YAML frontmatter, as `utils/frontmatter.ts` parses it.

use ultron_json::JsonValue;

/// Frontmatter and body of a markdown file. `frontmatter` is `JsonValue::Null` when absent.
pub struct Parsed {
    pub frontmatter: JsonValue,
    pub body: String,
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Split and parse frontmatter. Errors carry the YAML parser message.
pub fn parse(content: &str) -> Result<Parsed, String> {
    let normalized = normalize_newlines(crate::paths::strip_bom(content));
    let none = |body: String| {
        Ok(Parsed {
            frontmatter: JsonValue::Null,
            body,
        })
    };
    if !normalized.starts_with("---") {
        return none(normalized);
    }
    let Some(end) = normalized[3..].find("\n---").map(|idx| idx + 3) else {
        return none(normalized);
    };
    let yaml = normalized.get(4..end).unwrap_or("");
    let body = normalized[end + 4..].trim().to_string();
    if yaml.is_empty() {
        return none(body);
    }
    let frontmatter = crate::yaml_parser::parse_yaml(yaml)?;
    Ok(Parsed { frontmatter, body })
}

/// The body with frontmatter removed (`stripFrontmatter`).
pub fn strip(content: &str) -> Result<String, String> {
    parse(content).map(|parsed| parsed.body)
}

pub fn string_field<'a>(frontmatter: &'a JsonValue, key: &str) -> Option<&'a str> {
    frontmatter.get(key)?.as_str()
}

/// Return the parsed frontmatter as [`JsonValue`].
pub fn to_json(value: &JsonValue) -> JsonValue {
    value.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontmatter_splits_yaml_and_body() {
        let input = "\u{feff}---\r\nname: x\r\ndescription: |\r\n  two\r\n  lines\r\n---\r\n\r\nBody\r\n";
        let parsed = parse(input).unwrap();
        assert_eq!(string_field(&parsed.frontmatter, "name"), Some("x"));
        assert_eq!(
            string_field(&parsed.frontmatter, "description"),
            Some("two\nlines\n")
        );
        assert_eq!(parsed.body, "Body");
        let plain = parse("no frontmatter\n").unwrap();
        assert_eq!(plain.body, "no frontmatter\n");
        assert!(plain.frontmatter.is_null());
        assert!(parse("---\nname: [unclosed\n---\n").is_err());
    }
}
