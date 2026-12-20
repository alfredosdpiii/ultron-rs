//! The sessions-root layout every reader shares (`session_journal::catalog`).

use crate::common::TempDir;
use session_journal::catalog;
use session_journal::{SessionRepo, TestClock};
use std::time::{Duration, UNIX_EPOCH};

#[test]
fn directory_name_matches_jsonl_repo() {
    for (cwd, want) in [
        ("/home/u/p", "--home-u-p--"),
        ("/", "----"),
        ("C:\\Users\\x", "--C--Users-x--"),
        ("/a:b/c", "--a-b-c--"),
        ("rel/x", "--rel-x--"),
        ("//double", "---double--"),
    ] {
        assert_eq!(catalog::session_directory_name(cwd), want, "{cwd}");
    }
}

#[test]
fn catalog_lists_v4_and_v3_newest_first() {
    let dir = TempDir::new("catalog");
    let repo = SessionRepo::new(dir.path(), TestClock::shared(1_790_000_000_000, 1));
    let v4 = repo
        .create("/w", Some("v4"), None)
        .unwrap()
        .metadata()
        .path
        .clone();
    let folder = dir.path().join(catalog::session_directory_name("/w"));
    let v3 = folder.join("legacy.jsonl");
    let v3_header = concat!(
        r#"{"type":"session","version":3,"id":"v3","#,
        r#""timestamp":"2026-01-01T00:00:00.000Z","cwd":"/w"}"#,
        "\n",
    );
    std::fs::write(&v3, v3_header).unwrap();
    std::fs::write(folder.join("junk.jsonl"), "not json\n").unwrap();
    std::fs::write(folder.join("notes.txt"), "").unwrap();
    for (path, seconds) in [(&v4, 1_000), (&v3, 2_000)] {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    }
    let ids = |listed: Vec<session_journal::Metadata>| {
        listed.into_iter().map(|m| m.id).collect::<Vec<_>>()
    };
    assert_eq!(ids(catalog::list(dir.path(), Some("/w"))), ["v3", "v4"]);
    assert!(catalog::list(dir.path(), Some("/elsewhere")).is_empty());
    assert_eq!(
        catalog::find(dir.path(), "v4").unwrap().map(|m| m.path),
        Some(v4.clone())
    );
    assert_eq!(catalog::find(dir.path(), "missing"), Ok(None));
    std::fs::copy(&v4, folder.join("copy.jsonl")).unwrap();
    assert_eq!(
        catalog::find(dir.path(), "v4"),
        Err("Session v4 is ambiguous: more than one session file has this id".to_string())
    );
}

#[test]
fn catalog_reads_only_the_header_line() {
    let dir = TempDir::new("header-line");
    let path = dir.path().join("s.jsonl");
    std::fs::write(&path, "first\nsecond\n").unwrap();
    assert_eq!(
        session_journal::io::first_line(&path).unwrap(),
        ("first".to_string(), true)
    );
    std::fs::write(&path, "unterminated").unwrap();
    assert_eq!(
        session_journal::io::first_line(&path).unwrap(),
        ("unterminated".to_string(), false)
    );
}
