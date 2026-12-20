//! The order of a directory's session listing (`ultron -r`, `/resume`).

use crate::common::TempDir;
use session_journal::names;
use session_journal::{SessionRepo, TestClock};
use std::time::{Duration, UNIX_EPOCH};

#[test]
fn lists_sessions_newest_modified_first() {
    let dir = TempDir::new("listing-order");
    let repo = SessionRepo::new(dir.path(), TestClock::shared(1_790_000_000_000, 1));
    let mut paths = Vec::new();
    for (id, cwd) in [
        ("a", "/w"),
        ("b", "/w"),
        ("c", "/w"),
        ("d", "/w"),
        ("e", "/elsewhere"),
    ] {
        let session = repo.create(cwd, Some(id), None).unwrap();
        paths.push((id, session.metadata().path.clone()));
    }
    let mtime = |id: &str, seconds: u64| {
        let path = &paths.iter().find(|(i, _)| *i == id).unwrap().1;
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    };

    for (id, secs) in [("a", 3_000), ("b", 1_000), ("c", 2_000), ("d", 2_000), ("e", 9_000)] {
        mtime(id, secs);
    }

    let listed: Vec<String> = names::list_sessions(dir.path(), "/w")
        .into_iter()
        .map(|s| s.metadata.id)
        .collect();
    assert_eq!(listed, ["a", "d", "c", "b"]);
}
