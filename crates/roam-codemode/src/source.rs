//! First-line `// @options: {...}` directive parser matching upstream `packages/codemode/src/source.ts`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CODEMODE_OPTIONS_PREFIX: &str = "// @options:";
pub const MAX_TIMEOUT_MS: u64 = 10 * 60 * 1000;
const FIELD_MAX_OUTPUT_TOKENS: &str = "max_output_tokens";
const FIELD_TIMEOUT_MS: &str = "timeout_ms";
const SUPPORTED_FIELDS: &[&str] = &[FIELD_MAX_OUTPUT_TOKENS, FIELD_TIMEOUT_MS];
const SUPPORTED_FIELDS_TEXT: &str = "`max_output_tokens`, `timeout_ms`";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeSourceOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCodemodeSource {
    pub code: String,
    pub options: CodemodeSourceOptions,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodemodeSourceError {
    pub message: String,
}

impl std::fmt::Display for CodemodeSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CodemodeSourceError {}

fn parse_options(directive: &str) -> Result<CodemodeSourceOptions, CodemodeSourceError> {
    if directive.is_empty() {
        return Err(CodemodeSourceError {
            message: format!("@options must be a JSON object with supported fields {SUPPORTED_FIELDS_TEXT}"),
        });
    }
    let value: Value = serde_json::from_str(directive).map_err(|err| CodemodeSourceError {
        message: format!("@options must be valid JSON with supported fields {SUPPORTED_FIELDS_TEXT}: {err}"),
    })?;
    let Some(fields) = value.as_object() else {
        return Err(CodemodeSourceError {
            message: format!("@options must be a JSON object with supported fields {SUPPORTED_FIELDS_TEXT}"),
        });
    };
    for key in fields.keys() {
        if !SUPPORTED_FIELDS.contains(&key.as_str()) {
            return Err(CodemodeSourceError {
                message: format!("@options only supports {SUPPORTED_FIELDS_TEXT}; got `{key}`"),
            });
        }
    }
    let mut options = CodemodeSourceOptions::default();
    if let Some(raw) = fields.get(FIELD_MAX_OUTPUT_TOKENS) {
        let Some(n) = raw.as_u64() else {
            return Err(CodemodeSourceError {
                message: "@options field `max_output_tokens` must be a non-negative safe integer".to_owned(),
            });
        };
        options.max_output_tokens = Some(n);
    }
    if let Some(raw) = fields.get(FIELD_TIMEOUT_MS) {
        let Some(n) = raw.as_u64() else {
            return Err(CodemodeSourceError {
                message: format!("@options field `timeout_ms` must be a positive integer up to {MAX_TIMEOUT_MS}"),
            });
        };
        if n == 0 || n > MAX_TIMEOUT_MS {
            return Err(CodemodeSourceError {
                message: format!("@options field `timeout_ms` must be a positive integer up to {MAX_TIMEOUT_MS}"),
            });
        }
        options.timeout_ms = Some(n);
    }
    Ok(options)
}

/// Splits an optional first-line `// @options: {...}` directive from JavaScript source,
/// keeping a leading newline so line numbers in script stack traces remain unchanged.
pub fn parse_codemode_source(input: &str) -> Result<ParsedCodemodeSource, CodemodeSourceError> {
    if input.trim().is_empty() {
        return Err(CodemodeSourceError {
            message: r#"Expected JavaScript source text (non-empty). Provide JS only, optionally with a first line `// @options: {"max_output_tokens": 1000}`."#.to_owned(),
        });
    }
    let lines: Vec<&str> = input.split('\n').collect();
    for (idx, line) in lines.iter().enumerate().skip(1) {
        if line.trim_start().starts_with(CODEMODE_OPTIONS_PREFIX) {
            return Err(CodemodeSourceError {
                message: format!(
                    "The {CODEMODE_OPTIONS_PREFIX} line must be the first line of the input; found one on line {}",
                    idx + 1
                ),
            });
        }
    }
    let first_line = lines.first().copied().unwrap_or("").trim_end_matches('\r');
    let trimmed = first_line.trim_start();
    if !trimmed.starts_with(CODEMODE_OPTIONS_PREFIX) {
        return Ok(ParsedCodemodeSource {
            code: input.to_owned(),
            options: CodemodeSourceOptions::default(),
        });
    }
    let code = match input.find('\n') {
        Some(nl) => &input[nl..],
        None => "",
    };
    if code.trim().is_empty() {
        return Err(CodemodeSourceError {
            message: "The @options line must be followed by JavaScript source on subsequent lines".to_owned(),
        });
    }
    let directive = trimmed[CODEMODE_OPTIONS_PREFIX.len()..].trim();
    let options = parse_options(directive)?;
    Ok(ParsedCodemodeSource {
        code: code.to_owned(),
        options,
    })
}
