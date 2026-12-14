//! Equivalence and deterministic stateful property tests for the indexed session scanner.
//!
//! Compares indexed `catalog::{list, find}` and `names::{list_briefs, list_sessions, list_all_sessions,
//! resolve_resume_brief}` against a clean-room naive full-file scanner across edge cases and 12,000 randomized
//! stateful operations (60 seeds x 200 ops).

use serde_json::{Value, json};
use session_journal::catalog::{self, metadata_from_header_for_test};
use session_journal::codec::{self, ParsedHeader};
use session_journal::index::{details_index_path, meta_index_path};
use session_journal::legacy_v3::normalize_header;
use session_journal::names::{
    self, AUTO_NAME_KEY, SessionBrief, SessionDetails, SessionListing, resolve_resume, resolve_resume_brief,
};
use session_journal::ns::SESSION_NAME;
use session_journal::{Metadata, SessionRepo, SystemClock};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

fn ref_read_metadata(path: &Path) -> Option<Metadata> {
    let (line, _) = session_journal::io::first_line(path).ok()?;
    let modified = session_journal::io::mtime_ms(path).unwrap_or(0.0);
    let header = match codec::parse_header(&line).ok()? {
        ParsedHeader::V4(h) => h,
        ParsedHeader::V3(h) => normalize_header(&h),
    };
    Some(metadata_from_header_for_test(&header, path, modified))
}

fn ref_search_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) if !blocks.iter().any(Value::is_null) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .map(|b| match b.get("text") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => String::new(),
                Some(Value::Bool(v)) => v.to_string(),
                Some(Value::Number(n)) => n.to_string(),
                Some(Value::Object(_)) => "[object Object]".into(),
                Some(Value::Array(_)) => String::new(),
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

fn ref_content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| p["type"] == "text")
            .map(|p| match &p["text"] {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => jsrt::json::stringify(other),
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

#[derive(Default)]
struct RefDetailsAcc {
    name: Option<String>,
    automatic: Option<String>,
    first: String,
    all: Vec<String>,
    count: usize,
}

impl RefDetailsAcc {
    fn apply_message(&mut self, m: &Value) {
        let role = &m["message"]["role"];
        if role != "user" && role != "assistant" {
            return;
        }
        self.count += 1;
        if role == "user" && self.first.is_empty() {
            self.first = ref_content_text(&m["message"]["content"]);
        }
        let Some(content) = m["message"].get("content") else {
            return;
        };
        let t = ref_search_text(content);
        if !t.is_empty() {
            self.all.push(t);
        }
    }

    fn apply(&mut self, m: &Value) {
        let kind = m.get("kind").and_then(Value::as_str);
        if kind == Some("value") && m["namespace"] == SESSION_NAME {
            self.name = (m["op"] == "set")
                .then(|| m["value"].as_str().map(str::to_string))
                .flatten();
            return;
        }
        if kind == Some("value") && m["namespace"] == session_journal::ns::MODULE && m["key"] == AUTO_NAME_KEY {
            self.automatic = (m["op"] == "set")
                .then(|| m["value"]["automatic"].as_str().map(str::to_string))
                .flatten();
            return;
        }
        if m["type"] == "session_info" {
            self.name = m["name"]
                .as_str()
                .map(jsrt::string::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_string);
            return;
        }
        if (kind == Some("entry") || kind.is_none()) && m["type"] == "message" {
            self.apply_message(m);
        }
    }
}

fn ref_session_details(text: &str) -> SessionDetails {
    let mut acc = RefDetailsAcc::default();
    for line in text.split('\n').filter(|l| !l.trim().is_empty()) {
        let Ok(parsed) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let mut mutations = match parsed {
            Value::Array(items) => items,
            other => vec![other],
        };
        mutations.iter_mut().for_each(codec::rename_legacy);
        for m in mutations.iter().filter(|m| m.is_object()) {
            acc.apply(m);
        }
    }
    SessionDetails {
        automatic_name: acc.name.is_some() && acc.name == acc.automatic,
        name: acc.name,
        first_message: acc.first,
        all_messages_text: acc.all.join(" "),
        message_count: acc.count,
    }
}

fn ref_list_metadata(root: &Path, cwd: Option<&str>) -> Vec<Metadata> {
    let cwd = cwd.map(catalog::absolute);
    let mut found: Vec<Metadata> = catalog::session_files(root)
        .iter()
        .filter_map(|p| ref_read_metadata(p))
        .filter(|m| cwd.as_ref().is_none_or(|c| *c == m.cwd))
        .collect();
    catalog::sort_newest(&mut found);
    found
}

fn ref_find_metadata(root: &Path, id: &str) -> Result<Option<Metadata>, String> {
    let files = catalog::session_files(root);
    let mut found = files.iter().filter_map(|p| ref_read_metadata(p)).filter(|m| m.id == id);
    match (found.next(), found.next()) {
        (Some(_), Some(_)) => Err(format!(
            "Session {id} is ambiguous: more than one session file has this id"
        )),
        (only, _) => Ok(only),
    }
}

fn ref_list_sessions(root: &Path, cwd: Option<&str>) -> Vec<SessionListing> {
    ref_list_metadata(root, cwd)
        .into_iter()
        .map(|metadata| {
            let text = fs::read_to_string(&metadata.path).unwrap_or_default();
            let d = ref_session_details(&text);
            SessionListing {
                metadata,
                name: d.name,
                automatic_name: d.automatic_name,
                first_message: d.first_message,
                all_messages_text: d.all_messages_text,
                message_count: d.message_count,
            }
        })
        .collect()
}

fn ref_list_briefs(root: &Path, cwd: &str) -> Vec<SessionBrief> {
    ref_list_sessions(root, Some(cwd))
        .into_iter()
        .map(|s| SessionBrief {
            metadata: s.metadata,
            name: s.name,
            automatic_name: s.automatic_name,
            first_message: s.first_message,
        })
        .collect()
}

fn assert_cwd_matches(root: &Path, cwd: &str, label: &str) {
    assert_eq!(
        catalog::list(root, Some(cwd)),
        ref_list_metadata(root, Some(cwd)),
        "{label} catalog::list({cwd})"
    );
    let briefs = names::list_briefs(root, cwd);
    assert_eq!(briefs, ref_list_briefs(root, cwd), "{label} list_briefs({cwd})");
    let sessions = names::list_sessions(root, cwd);
    assert_eq!(
        sessions,
        ref_list_sessions(root, Some(cwd)),
        "{label} list_sessions({cwd})"
    );
    if let Some(first) = briefs.first() {
        assert_eq!(
            resolve_resume_brief(&briefs, &first.metadata.id).map(|b| b.metadata.id.clone()),
            resolve_resume(&sessions, &first.metadata.id).map(|s| s.metadata.id.clone()),
            "{label} resolve_resume id mismatch"
        );
        if let Some(name) = &first.name {
            assert_eq!(
                resolve_resume_brief(&briefs, name).map(|b| b.metadata.id.clone()),
                resolve_resume(&sessions, name).map(|s| s.metadata.id.clone()),
                "{label} resolve_resume name mismatch"
            );
        }
    }
}

fn assert_all_apis_match(root: &Path, cwds: &[&str], probe_ids: &[&str]) {
    let repo = SessionRepo::new(root, SystemClock::shared());
    assert_eq!(
        catalog::list(root, None),
        ref_list_metadata(root, None),
        "catalog::list(None)"
    );
    assert_eq!(
        names::list_all_sessions(&repo),
        ref_list_sessions(root, None),
        "names::list_all_sessions"
    );
    for &cwd in cwds {
        assert_cwd_matches(root, cwd, "all_apis");
    }
    for &id in probe_ids {
        assert_eq!(
            catalog::find(root, id),
            ref_find_metadata(root, id),
            "catalog::find({id})"
        );
    }
}

fn v4_header(id: &str, cwd: &str, created_at: i64) -> String {
    json!({
        "v": 4,
        "kind": "header",
        "id": id,
        "storageVersion": 1,
        "createdAt": created_at,
        "cwd": cwd
    })
    .to_string()
}

fn v3_header(id: &str, cwd: &str, ts: &str) -> String {
    json!({
        "type": "session",
        "version": 3,
        "id": id,
        "timestamp": ts,
        "cwd": cwd
    })
    .to_string()
}

fn msg_line(role: &str, text: &str) -> String {
    json!({
        "kind": "entry",
        "type": "message",
        "id": "m1",
        "timestamp": 1_700_000_000_000i64,
        "message": { "role": role, "content": text }
    })
    .to_string()
}

fn set_name_line(ns: &str, name: &str) -> String {
    json!({
        "kind": "value",
        "op": "set",
        "namespace": ns,
        "key": "",
        "value": name
    })
    .to_string()
}

fn set_auto_line(ns: &str, name: &str) -> String {
    json!({
        "kind": "value",
        "op": "set",
        "namespace": ns,
        "key": AUTO_NAME_KEY,
        "value": { "version": 1, "automatic": name }
    })
    .to_string()
}

fn set_mtime_secs(path: &Path, secs: u64) {
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
}

#[test]
fn index_equivalence_unicode_escapes_multimb_lossy_dirs_and_mutations() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    let cwd_ab = "/work/a/b";
    let cwd_dash = "/work/a-b";
    let cwd_other = "/work/other";

    // Both /work/a/b and /work/a-b map to --work-a-b--, testing lossy collision handling.
    let shared_dir = root.join(catalog::session_directory_name(cwd_ab));
    let legacy_dir = root.join("--legacy-mixed--");
    let other_dir = root.join(catalog::session_directory_name(cwd_other));
    fs::create_dir_all(&shared_dir).unwrap();
    fs::create_dir_all(&legacy_dir).unwrap();
    fs::create_dir_all(&other_dir).unwrap();

    let big_tool = format!(
        "{{\"kind\":\"entry\",\"type\":\"message\",\"message\":{{\"role\":\"toolResult\",\"content\":\"{}\\u0026\\u0027\\u0022\"}}}}",
        "x".repeat(2 * 1024 * 1024 + 123)
    );
    let escaped_user = r#"{"kind":"entry","type":"message","message":{"\u0072ole":"\u0075ser","content":[{"type":"text","text":"こんにちは 🚀 مرحبا"}]}}"#;
    let escaped_asst =
        r#"{"kind":"entry","type":"message","message":{"role":"\u0061ssistant","content":"reply with \u0026 ok"}}"#;
    let escaped_name =
        r#"{"kind":"value","op":"set","namespace":"ultron.\u0073ession.name","key":"","value":"日本語タイトル 🎯"}"#;
    let escaped_auto = r#"{"kind":"value","op":"set","namespace":"ultron.module","key":"\u0073ession-name","value":{"version":1,"automatic":"日本語タイトル 🎯"}}"#;
    let s1 = shared_dir.join("s1.jsonl");
    fs::write(
        &s1,
        format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{{\"broken\":",
            v4_header("s1-unicode", cwd_ab, 1000),
            big_tool,
            escaped_user,
            escaped_asst,
            escaped_name,
            escaped_auto,
        ),
    )
    .unwrap();
    set_mtime_secs(&s1, 1_700_000_100);

    let s2 = shared_dir.join("s2.jsonl");
    fs::write(
        &s2,
        format!(
            "{}\n{}\n{}\n{}\n",
            v4_header("s2-dash", cwd_dash, 2000),
            msg_line("user", "dash prompt"),
            set_name_line("pi.session.name", "Pi Legacy Name"),
            set_auto_line("pi.module", "Pi Legacy Name"),
        ),
    )
    .unwrap();
    set_mtime_secs(&s2, 1_700_000_200);

    let s3 = legacy_dir.join("legacy-v3.jsonl");
    fs::write(
        &s3,
        format!(
            "{}\n{}\n{}\n",
            v3_header("s3-legacy", cwd_ab, "2026-01-02T03:04:05.000Z"),
            json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": "v3 first"}]}}),
            json!({"type": "session_info", "name": "  V3 Trimmed Name  "}),
        ),
    )
    .unwrap();
    set_mtime_secs(&s3, 1_700_000_300);

    let junk = shared_dir.join("junk.jsonl");
    fs::write(&junk, "not valid json\n").unwrap();
    set_mtime_secs(&junk, 1_700_000_050);

    let initially_empty = other_dir.join("late.jsonl");
    fs::write(&initially_empty, "").unwrap();
    set_mtime_secs(&initially_empty, 1_700_000_050);

    let cwds = [cwd_ab, cwd_dash, cwd_other, "/work/nonexistent"];
    let ids = ["s1-unicode", "s2-dash", "s3-legacy", "late-id", "missing"];

    assert_all_apis_match(root, &cwds, &ids);
    assert_all_apis_match(root, &cwds, &ids);

    let ab_briefs = names::list_briefs(root, cwd_ab);
    assert_eq!(ab_briefs.len(), 2);
    let s1_brief = ab_briefs.iter().find(|b| b.metadata.id == "s1-unicode").unwrap();
    assert_eq!(s1_brief.name.as_deref(), Some("日本語タイトル 🎯"));
    assert!(s1_brief.automatic_name);
    assert_eq!(s1_brief.first_message, "こんにちは 🚀 مرحبا");

    fs::write(
        &initially_empty,
        format!(
            "{}\n{}\n",
            v4_header("late-id", cwd_other, 5000),
            msg_line("user", "arrived")
        ),
    )
    .unwrap();
    assert_all_apis_match(root, &cwds, &ids);

    let mut f = OpenOptions::new().append(true).open(&s1).unwrap();
    writeln!(f, "\n{}", set_name_line(SESSION_NAME, "Manual Override")).unwrap();
    drop(f);
    assert_all_apis_match(root, &cwds, &ids);
    let s1_after = names::list_briefs(root, cwd_ab)
        .into_iter()
        .find(|b| b.metadata.id == "s1-unicode")
        .unwrap();
    assert_eq!(s1_after.name.as_deref(), Some("Manual Override"));
    assert!(!s1_after.automatic_name);

    let dup = other_dir.join("dup-s2.jsonl");
    fs::copy(&s2, &dup).unwrap();
    assert_all_apis_match(root, &cwds, &ids);
    assert!(catalog::find(root, "s2-dash").is_err());
    fs::remove_file(&dup).unwrap();
    assert_all_apis_match(root, &cwds, &ids);
    assert!(catalog::find(root, "s2-dash").unwrap().is_some());
}

#[test]
fn index_equivalence_corrupt_indexes_and_readonly_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cwd = "/work/corrupt-test";
    let dir_name = catalog::session_directory_name(cwd);
    let dir = root.join(&dir_name);
    fs::create_dir_all(&dir).unwrap();

    let s1 = dir.join("s1.jsonl");
    fs::write(
        &s1,
        format!(
            "{}\n{}\n{}\n",
            v4_header("c1", cwd, 1000),
            msg_line("user", "hello corrupt"),
            set_name_line(SESSION_NAME, "Named"),
        ),
    )
    .unwrap();
    set_mtime_secs(&s1, 1_700_000_000);

    assert_all_apis_match(root, &[cwd], &["c1"]);
    let meta_path = meta_index_path(root);
    let details_path = details_index_path(root, &dir_name);
    assert!(
        meta_path.is_file(),
        "Tier 1 meta index missing at {}",
        meta_path.display()
    );
    assert!(
        details_path.is_file(),
        "Tier 2 details index missing at {}",
        details_path.display()
    );

    let valid_meta = fs::read(&meta_path).unwrap();
    let valid_details = fs::read(&details_path).unwrap();

    let corruptions: Vec<Vec<u8>> = vec![
        vec![],
        b"SHORT".to_vec(),
        valid_meta[..valid_meta.len() / 2].to_vec(),
        {
            let mut b = valid_meta.clone();
            b[0] ^= 0xFF;
            b
        },
        {
            let mut b = valid_meta.clone();
            b[8] = 99;
            b
        },
        {
            let mut b = valid_meta.clone();
            let last = b.len() - 1;
            b[last] ^= 0x01;
            b
        },
    ];
    for bad in corruptions {
        fs::write(&meta_path, &bad).unwrap();
        fs::write(&details_path, &valid_details[..valid_details.len().min(bad.len())]).unwrap();
        assert_all_apis_match(root, &[cwd], &["c1"]);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::remove_file(&meta_path);
        let _ = fs::remove_file(&details_path);
        let ro_parent = meta_path.parent().unwrap().to_path_buf();
        let orig_mode = fs::metadata(&ro_parent).unwrap().permissions().mode();
        fs::set_permissions(&ro_parent, fs::Permissions::from_mode(0o555)).unwrap();
        let listed = names::list_briefs(root, cwd);
        let full = names::list_sessions(root, cwd);
        fs::set_permissions(&ro_parent, fs::Permissions::from_mode(orig_mode)).unwrap();
        assert_eq!(listed, ref_list_briefs(root, cwd));
        assert_eq!(full, ref_list_sessions(root, Some(cwd)));
    }
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9E37_79B9_7F4A_7C15))
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, upper: usize) -> usize {
        if upper == 0 { 0 } else { (self.next() as usize) % upper }
    }
}

struct TrackedFile {
    path: PathBuf,
    id: String,
    is_v3: bool,
}

const PROP_CWDS: [&str; 4] = ["/prop/a/b", "/prop/a-b", "/prop/alpha", "/prop/beta"];

struct PropEnv<'a> {
    root: &'a Path,
    seed: u64,
    rng: Rng,
    tracked: Vec<TrackedFile>,
    next_id: u64,
    clock_sec: u64,
}

impl<'a> PropEnv<'a> {
    fn new(root: &'a Path, seed: u64) -> Self {
        Self {
            root,
            seed,
            rng: Rng::new(seed.wrapping_mul(0x517C_C1B7_2722_0A95)),
            tracked: Vec::new(),
            next_id: 1,
            clock_sec: 1_700_000_000,
        }
    }

    fn create_v4(&mut self) {
        let cwd = PROP_CWDS[self.rng.range(PROP_CWDS.len())];
        let dir_name = if self.rng.range(6) == 0 {
            "--legacy-bucket--".to_string()
        } else {
            catalog::session_directory_name(cwd)
        };
        let dir = self.root.join(dir_name);
        fs::create_dir_all(&dir).unwrap();
        let id = format!("s{}-{}", self.seed, self.next_id);
        self.next_id += 1;
        let path = dir.join(format!("f{}.jsonl", self.next_id));
        let mut body = format!("{}\n", v4_header(&id, cwd, (self.clock_sec * 1000) as i64));
        if self.rng.range(2) == 0 {
            let line = if self.rng.range(5) == 0 {
                r#"{"kind":"entry","type":"message","message":{"\u0072ole":"\u0075ser","content":"escaped hi"}}"#
                    .to_string()
            } else {
                msg_line("user", &format!("hello {id}"))
            };
            body.push_str(&line);
            body.push('\n');
        }
        if self.rng.range(3) == 0 {
            let use_pi = self.rng.range(4) == 0;
            let ns = if use_pi { "pi.session.name" } else { SESSION_NAME };
            body.push_str(&format!("{}\n", set_name_line(ns, &format!("Title {id}"))));
            if self.rng.range(2) == 0 {
                let mod_ns = if use_pi {
                    "pi.module"
                } else {
                    session_journal::ns::MODULE
                };
                body.push_str(&format!("{}\n", set_auto_line(mod_ns, &format!("Title {id}"))));
            }
        }
        fs::write(&path, body).unwrap();
        // Mix old (non-racy cache hit) and current (racy same-tick) mtimes.
        if self.rng.range(4) != 0 {
            set_mtime_secs(&path, self.clock_sec);
        }
        self.tracked.push(TrackedFile { path, id, is_v3: false });
    }

    fn create_v3(&mut self) {
        let cwd = PROP_CWDS[self.rng.range(PROP_CWDS.len())];
        let dir = self.root.join(catalog::session_directory_name(cwd));
        fs::create_dir_all(&dir).unwrap();
        let id = format!("v3-{}-{}", self.seed, self.next_id);
        self.next_id += 1;
        let path = dir.join(format!("v3-{}.jsonl", self.next_id));
        let mut body = format!("{}\n", v3_header(&id, cwd, "2026-03-04T05:06:07.000Z"));
        if self.rng.range(2) == 0 {
            body.push_str(&format!(
                "{}\n",
                json!({"type": "message", "message": {"role": "user", "content": format!("v3 msg {id}")}})
            ));
        }
        if self.rng.range(2) == 0 {
            body.push_str(&format!(
                "{}\n",
                json!({"type": "session_info", "name": format!("V3 {id}")})
            ));
        }
        fs::write(&path, body).unwrap();
        if self.rng.range(4) != 0 {
            set_mtime_secs(&path, self.clock_sec);
        }
        self.tracked.push(TrackedFile { path, id, is_v3: true });
    }

    fn append_existing(&mut self, op_idx: usize) {
        let idx = self.rng.range(self.tracked.len());
        let is_v3 = self.tracked[idx].is_v3;
        let path = self.tracked[idx].path.clone();
        let line = match self.rng.range(5) {
            0 => msg_line("user", &format!("u-{op_idx}")),
            1 => msg_line("assistant", &format!("a-{op_idx}")),
            2 => msg_line("toolResult", &"noise".repeat(64)),
            3 if is_v3 => json!({"type": "session_info", "name": format!("Ren {op_idx}")}).to_string(),
            3 if self.rng.range(3) == 0 => {
                json!({"kind": "value", "op": "delete", "namespace": SESSION_NAME, "key": ""}).to_string()
            }
            3 => set_name_line(SESSION_NAME, &format!("Ren {op_idx}")),
            _ => "{not-json-torn-line".to_string(),
        };
        if let Ok(mut f) = OpenOptions::new().append(true).open(&path) {
            let _ = writeln!(f, "{line}");
        }
        if self.rng.range(3) != 0 {
            set_mtime_secs(&path, self.clock_sec);
        }
    }

    fn tamper_indexes(&mut self) {
        let meta_path = meta_index_path(self.root);
        let cwd = PROP_CWDS[self.rng.range(PROP_CWDS.len())];
        let det_path = details_index_path(self.root, &catalog::session_directory_name(cwd));
        match self.rng.range(3) {
            0 => {
                let _ = fs::remove_file(&meta_path);
            }
            1 => {
                let _ = fs::write(&meta_path, b"CORRUPT_META_BYTES");
            }
            _ => {
                let _ = fs::write(&det_path, b"BAD_DET");
            }
        }
    }

    fn step(&mut self, op_idx: usize) {
        self.clock_sec += 7;
        match self.rng.range(100) {
            0..=21 => self.create_v4(),
            22..=31 => self.create_v3(),
            32..=55 if !self.tracked.is_empty() => self.append_existing(op_idx),
            56..=65 if !self.tracked.is_empty() => {
                let idx = self.rng.range(self.tracked.len());
                let removed = self.tracked.swap_remove(idx);
                let _ = fs::remove_file(&removed.path);
            }
            66..=72 if !self.tracked.is_empty() => {
                let idx = self.rng.range(self.tracked.len());
                set_mtime_secs(&self.tracked[idx].path, self.clock_sec + 500);
            }
            73..=78 => {
                let cwd = PROP_CWDS[self.rng.range(PROP_CWDS.len())];
                let dir = self.root.join(catalog::session_directory_name(cwd));
                fs::create_dir_all(&dir).unwrap();
                let p = dir.join(format!("junk-{op_idx}.jsonl"));
                fs::write(&p, if self.rng.range(2) == 0 { "" } else { "corrupt\n" }).unwrap();
                set_mtime_secs(&p, self.clock_sec);
            }
            79..=84 => self.tamper_indexes(),
            _ => {
                let cwd = PROP_CWDS[self.rng.range(PROP_CWDS.len())];
                let probe_id = self
                    .tracked
                    .get(self.rng.range(self.tracked.len()))
                    .map_or("missing", |t| t.id.as_str());
                let label = format!("seed={} op={op_idx}", self.seed);
                assert_cwd_matches(self.root, cwd, &label);
                assert_eq!(
                    catalog::find(self.root, probe_id),
                    ref_find_metadata(self.root, probe_id),
                    "{label} find({probe_id})"
                );
            }
        }
    }
}

#[test]
fn index_stateful_property_equivalence_60_seeds_12000_ops() {
    const SEEDS: u64 = 60;
    const OPS_PER_SEED: usize = 200;

    let mut total_ops = 0usize;
    for seed in 1..=SEEDS {
        let tmp = tempfile::tempdir().unwrap();
        let mut env = PropEnv::new(tmp.path(), seed);
        for op_idx in 0..OPS_PER_SEED {
            total_ops += 1;
            env.step(op_idx);
        }
        let probe_ids: Vec<&str> = env.tracked.iter().take(3).map(|t| t.id.as_str()).collect();
        assert_all_apis_match(tmp.path(), &PROP_CWDS, &probe_ids);
    }
    assert!(total_ops >= 10_000, "expected >=10,000 property ops, ran {total_ops}");
}
