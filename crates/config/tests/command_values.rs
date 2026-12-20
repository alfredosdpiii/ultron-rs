//! `!command` config values in `auth.json`.

use std::collections::HashMap;

use config::auth;

use crate::common::TempDir;

fn none(_: &str) -> Option<String> {
    None
}

#[test]
fn command_values_run_and_trim() {
    assert_eq!(
        auth::resolve_config_value("!echo '  spaced-key  '", &none)
            .unwrap()
            .as_deref(),
        Some("spaced-key")
    );
    assert_eq!(
        auth::resolve_config_value("!printf 'line1\\nline2'", &none)
            .unwrap()
            .as_deref(),
        Some("line1\nline2")
    );
    assert_eq!(
        auth::resolve_config_value("!echo 'hello world' | tr ' ' '-'", &none)
            .unwrap()
            .as_deref(),
        Some("hello-world")
    );
}

#[test]
fn failing_command_values_resolve_none() {
    for command in ["!exit 1", "!nonexistent-command-12345", "!printf ''"] {
        assert_eq!(auth::resolve_config_value(command, &none).unwrap(), None, "{command}");
    }
}

#[test]
fn command_values_cached_until_cleared() {
    let dir = TempDir::new("cmd-cache");
    let counter = dir.path().join("counter");
    std::fs::write(&counter, "0").unwrap();
    let path = counter.display().to_string();
    let success = format!(
        "!sh -c 'count=$(cat \"{path}\"); echo $((count + 1)) > \"{path}\"; echo value'"
    );
    let read = || std::fs::read_to_string(&counter).unwrap().trim().to_string();

    assert_eq!(auth::resolve_config_value(&success, &none).unwrap().as_deref(), Some("value"));
    assert_eq!(auth::resolve_config_value(&success, &none).unwrap().as_deref(), Some("value"));
    assert_eq!(read(), "1");

    let failure =
        format!("!sh -c 'count=$(cat \"{path}\"); echo $((count + 1)) > \"{path}\"; exit 1'");
    assert_eq!(auth::resolve_config_value(&failure, &none).unwrap(), None);
    assert_eq!(auth::resolve_config_value(&failure, &none).unwrap(), None);
    assert_eq!(read(), "2");

    auth::clear_command_cache();
    assert_eq!(auth::resolve_config_value(&success, &none).unwrap().as_deref(), Some("value"));
    assert_eq!(read(), "3");
}

#[test]
fn stored_command_keys_resolve_like_ts() {
    let credential = ultron_json::parse(r#"{"type":"api_key","key":"!printf 'command-key'"}"#).unwrap();
    let expected = ultron_json::parse(r#"{"type":"api_key","key":"command-key"}"#).unwrap();
    assert_eq!(auth::resolve_stored_api_key(credential, &none).unwrap(), Some(expected));

    let failing = ultron_json::parse(r#"{"type":"api_key","key":"!exit 7"}"#).unwrap();
    let empty_key = ultron_json::parse(r#"{"type":"api_key"}"#).unwrap();
    assert_eq!(auth::resolve_stored_api_key(failing, &none).unwrap(), Some(empty_key));

    let escaped = ultron_json::parse(r#"{"type":"api_key","key":"$!printf nope"}"#).unwrap();
    let literal = ultron_json::parse(r#"{"type":"api_key","key":"!printf nope"}"#).unwrap();
    assert_eq!(auth::resolve_stored_api_key(escaped, &none).unwrap(), Some(literal));
}

#[test]
fn config_values_resolve_uncached() {
    let env: HashMap<&str, &str> = [("A", "x"), ("B", "y"), ("EMPTY", "")]
        .into_iter()
        .collect();
    let lookup = |name: &str| env.get(name).map(std::string::ToString::to_string);
    let resolve = |value: &str| auth::resolve_uncached(value, &lookup, &[]);

    assert_eq!(resolve("literal").as_deref(), Some("literal"));
    assert_eq!(resolve("$A").as_deref(), Some("x"));
    assert_eq!(resolve("pre-${A}-$B-post").as_deref(), Some("pre-x-y-post"));
    assert_eq!(resolve("$$A and $!").as_deref(), Some("$A and !"));
    assert_eq!(resolve("${not a name}").as_deref(), Some("${not a name}"));

    assert_eq!(resolve("$EMPTY"), None);
    assert_eq!(resolve("$MISSING"), None);
    assert_eq!(resolve("!printf '  out  '").as_deref(), Some("out"));
    assert_eq!(resolve("!true"), None);
    assert_eq!(resolve("!exit 1"), None);

    assert_eq!(auth::env_names("$A ${B} $A $$C"), ["A", "B"]);
    assert!(auth::env_names("!echo $A").is_empty());
    assert_eq!(auth::resolve_or_err("lit$", "x", &lookup, &[]).as_deref(), Ok("lit$"));
    assert_eq!(
        auth::resolve_or_err("$EMPTY", "the key", &lookup, &[]).unwrap_err(),
        "Failed to resolve the key from environment variable: EMPTY"
    );
}

#[test]
fn command_values_see_extra_env() {
    let envs = [("ULTRON_TEST_EXTRA".to_string(), "from-overlay".to_string())];
    assert_eq!(
        auth::resolve_uncached("!printf %s \"$ULTRON_TEST_EXTRA\"", &none, &envs).as_deref(),
        Some("from-overlay")
    );
    assert_eq!(
        auth::resolve_or_err("!exit 3", "the secret", &none, &envs).unwrap_err(),
        "Failed to resolve the secret from shell command: exit 3"
    );
}
