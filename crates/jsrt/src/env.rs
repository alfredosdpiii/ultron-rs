//! Shared environment-flag parsers, trimmed and ASCII case-insensitive.

/// Returns true for `"off"`, `"0"`, or `"false"`.
pub fn flag_off(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "off" | "0" | "false"
        )
    })
}

/// Returns true for `"off"`, `"0"`, `"false"`, or `"no"`.
pub fn flag_off_or_no(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "off" | "0" | "false" | "no"
        )
    })
}

/// Returns true for `"off"`, `"0"`, `"false"`, `"no"`, or `"none"`.
pub fn flag_off_or_none(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "off" | "0" | "false" | "no" | "none"
        )
    })
}

/// Returns true for `"on"`, `"1"`, `"true"`, or `"yes"`.
pub fn flag_on(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "on" | "1" | "true" | "yes"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flag_variants() {
        for off in ["off", "OFF", " 0 ", "False", "false\n"] {
            assert!(flag_off(Some(off)));
            assert!(flag_off_or_no(Some(off)));
            assert!(flag_off_or_none(Some(off)));
            assert!(!flag_on(Some(off)));
        }

        assert!(!flag_off(Some("no")));
        assert!(flag_off_or_no(Some(" NO ")));
        assert!(flag_off_or_none(Some(" None ")));

        for on in ["1", "true", "on", "YES"] {
            assert!(!flag_off_or_none(Some(on)));
            assert!(flag_on(Some(on)));
        }

        assert!(!flag_off(None) && !flag_on(None));
    }
}
