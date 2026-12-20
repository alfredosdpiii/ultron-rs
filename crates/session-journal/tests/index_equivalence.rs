//! Equivalence and deterministic stateful property tests for the indexed session scanner.

use crate::common::TempDir;
use session_journal::catalog::{self, metadata_from_header_for_test};
use session_journal::codec::{self, ParsedHeader};
use session_journal::index::{details_index_path, meta_index_path};
use session_journal::legacy_v3::normalize_header;
use session_journal::names::{
    self, AUTO_NAME_KEY, SessionBrief, SessionDetails, SessionListing, resolve_resume,
    resolve_resume_brief,
};
use session_journal::ns::SESSION_NAME;
use session_journal::{Metadata, SessionRepo, SystemClock};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use ultron_json::{JsonValue as Value, json_object};

static NULL_VALUE: Value = Value::Null;

fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&NULL_VALUE)
}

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
            .filter(|b| field(b, "type").as_str() == Some("text"))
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
            .filter(|p| field(p, "type").as_str() == Some("text"))
            .map(|p| match field(p, "text") {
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
        let message = field(m, "message");
        let role = field(message, "role").as_str();
        if !matches!(role, Some("user" | "assistant")) {
            return;
        }
        self.count += 1;
        if role == Some("user") && self.first.is_empty() {
            self.first = ref_content_text(field(message, "content"));
        }
        let Some(content) = message.get("content") else {
            return;
        };
        let t = ref_search_text(content);
        if !t.is_empty() {
            self.all.push(t);
        }
    }

    fn apply(&mut self, m: &Value) {
        let kind = m.get("kind").and_then(Value::as_str);
        if kind == Some("value") && field(m, "namespace").as_str() == Some(SESSION_NAME) {
            self.name = (field(m, "op").as_str() == Some("set"))
                .then(|| field(m, "value").as_str().map(str::to_string))
                .flatten();
            return;
        }
        let is_auto_key = kind == Some("value")
            && field(m, "namespace").as_str() == Some(session_journal::ns::MODULE)
            && field(m, "key").as_str() == Some(AUTO_NAME_KEY);
        if is_auto_key {
            self.automatic = (field(m, "op").as_str() == Some("set"))
                .then(|| {
                    field(field(m, "value"), "automatic")
                        .as_str()
                        .map(str::to_string)
                })
                .flatten();
            return;
        }
        if field(m, "type").as_str() == Some("session_info") {
            self.name = field(m, "name")
                .as_str()
                .map(jsrt::string::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_string);
            return;
        }
        if (kind == Some("entry") || kind.is_none())
            && field(m, "type").as_str() == Some("message")
        {
            self.apply_message(m);
        }
    }
}

fn ref_session_details(text: &str) -> SessionDetails {
    let mut acc = RefDetailsAcc::default();
    for line in text.split('\n').filter(|l| !l.trim().is_empty()) {
        let Ok(parsed) = ultron_json::parse(line) else {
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
    let mut found = files
        .iter()
        .filter_map(|p| ref_read_metadata(p))
        .filter(|m| m.id == id);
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
    json_object!(
        "v" => 4,
        "kind" => "header",
        "id" => id,
        "storageVersion" => 1,
        "createdAt" => created_at,
        "cwd" => cwd,
    )
    .to_string()
}

fn v3_header(id: &str, cwd: &str, ts: &str) -> String {
    json_object!(
        "type" => "session",
        "version" => 3,
        "id" => id,
        "timestamp" => ts,
        "cwd" => cwd,
    )
    .to_string()
}

fn msg_line(role: &str, text: &str) -> String {
    json_object!(
        "kind" => "entry",
        "type" => "message",
        "id" => "m1",
        "timestamp" => 1_700_000_000_000i64,
        "message" => json_object!("role" => role, "content" => text),
    )
    .to_string()
}

fn set_name_line(ns: &str, name: &str) -> String {
    json_object!(
        "kind" => "value",
        "op" => "set",
        "namespace" => ns,
        "key" => "",
        "value" => name,
    )
    .to_string()
}

fn set_auto_line(ns: &str, name: &str) -> String {
    json_object!(
        "kind" => "value",
        "op" => "set",
        "namespace" => ns,
        "key" => AUTO_NAME_KEY,
        "value" => json_object!("version" => 1, "automatic" => name),
    )
    .to_string()
}

fn set_mtime_secs(path: &Path, secs: u64) {
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

#[test]
fn index_equiv_unicode_and_mutations() {
    let tmp = TempDir::new("idx-unicode");
    let root = tmp.path();

    let cwd_ab = "/work/a/b";
    let cwd_dash = "/work/a-b";
    let cwd_other = "/work/other";

    let shared_dir = root.join(catalog::session_directory_name(cwd_ab));
    let legacy_dir = root.join("--legacy-mixed--");
    let other_dir = root.join(catalog::session_directory_name(cwd_other));
    fs::create_dir_all(&shared_dir).unwrap();
    fs::create_dir_all(&legacy_dir).unwrap();
    fs::create_dir_all(&other_dir).unwrap();

    let big_tool = format!(
        concat!(
            r#"{{"kind":"entry","type":"message","message":"#,
            r#"{{"role":"toolResult","content":"{}\u0026\u0027\u0022"}}}}"#,
        ),
        "x".repeat(2 * 1024 * 1024 + 123)
    );
    let escaped_user = concat!(
        r#"{"kind":"entry","type":"message","message":{"\u0072ole":"\u0075ser","#,
        r#""content":[{"type":"text","text":"こんにちは 🚀 مرحبا"}]}}"#,
    );
    let escaped_asst = concat!(
        r#"{"kind":"entry","type":"message","message":{"role":"\u0061ssistant","#,
        r#""content":"reply with \u0026 ok"}}"#,
    );
    let escaped_name = concat!(
        r#"{"kind":"value","op":"set","namespace":"ultron.\u0073ession.name","#,
        r#""key":"","value":"日本語タイトル 🎯"}"#,
    );
    let escaped_auto = concat!(
        r#"{"kind":"value","op":"set","namespace":"ultron.module","key":"\u0073ession-name","#,
        r#""value":{"version":1,"automatic":"日本語タイトル 🎯"}}"#,
    );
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
    let v3_msg = json_object!(
        "type" => "message",
        "message" => json_object!(
            "role" => "user",
            "content" => Value::Array(vec![json_object!("type" => "text", "text" => "v3 first")]),
        ),
    );
    let v3_info = json_object!("type" => "session_info", "name" => "  V3 Trimmed Name  ");
    fs::write(
        &s3,
        format!(
            "{}\n{}\n{}\n",
            v3_header("s3-legacy", cwd_ab, "2026-01-02T03:04:05.000Z"),
            v3_msg,
            v3_info,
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
    let s1_brief = ab_briefs
        .iter()
        .find(|b| b.metadata.id == "s1-unicode")
        .unwrap();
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
fn index_equiv_corrupt_and_readonly() {
    let tmp = TempDir::new("idx-corrupt");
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
    assert!(meta_path.is_file(), "meta index missing: {}", meta_path.display());
    assert!(
        details_path.is_file(),
        "details index missing: {}",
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
        fs::write(
            &details_path,
            &valid_details[..valid_details.len().min(bad.len())],
        )
        .unwrap();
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
        if upper == 0 {
            0
        } else {
            (self.next() as usize) % upper
        }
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
                concat!(
                    r#"{"kind":"entry","type":"message","message":"#,
                    r#"{"\u0072ole":"\u0075ser","content":"escaped hi"}}"#,
                )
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
            let mod_ns = if use_pi { "pi.module" } else { session_journal::ns::MODULE };
            body.push_str(&format!("{}\n", set_name_line(ns, &format!("Title {id}"))));
            if self.rng.range(2) == 0 {
                body.push_str(&format!("{}\n", set_auto_line(mod_ns, &format!("Title {id}"))));
            }
        }
        fs::write(&path, body).unwrap();
        if self.rng.range(4) != 0 {
            set_mtime_secs(&path, self.clock_sec);
        }
        self.tracked.push(TrackedFile {
            path,
            id,
            is_v3: false,
        });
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
            let msg = json_object!(
                "type" => "message",
                "message" => json_object!("role" => "user", "content" => format!("v3 msg {id}")),
            );
            body.push_str(&format!("{msg}\n"));
        }
        if self.rng.range(2) == 0 {
            let info = json_object!("type" => "session_info", "name" => format!("V3 {id}"));
            body.push_str(&format!("{info}\n"));
        }
        fs::write(&path, body).unwrap();
        if self.rng.range(4) != 0 {
            set_mtime_secs(&path, self.clock_sec);
        }
        self.tracked.push(TrackedFile {
            path,
            id,
            is_v3: true,
        });
    }

    fn append_existing(&mut self, op_idx: usize) {
        let idx = self.rng.range(self.tracked.len());
        let is_v3 = self.tracked[idx].is_v3;
        let path = self.tracked[idx].path.clone();
        let delete_name = json_object!(
            "kind" => "value",
            "op" => "delete",
            "namespace" => SESSION_NAME,
            "key" => "",
        );
        let v3_rename = json_object!(
            "type" => "session_info",
            "name" => format!("Ren {op_idx}"),
        );

        let line = match self.rng.range(5) {
            0 => msg_line("user", &format!("u-{op_idx}")),
            1 => msg_line("assistant", &format!("a-{op_idx}")),
            2 => msg_line("toolResult", &"noise".repeat(64)),
            3 if is_v3 => v3_rename.to_string(),
            3 if self.rng.range(3) == 0 => delete_name.to_string(),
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

    fn probe_random(&mut self, op_idx: usize) {
        let cwd = PROP_CWDS[self.rng.range(PROP_CWDS.len())];
        let probe_id = self
            .tracked
            .get(self.rng.range(self.tracked.len()))
            .map_or("missing", |t| t.id.as_str());
        let label = format!("seed={} op={op_idx}", self.seed);
        assert_cwd_matches(self.root, cwd, &label);
        let got = catalog::find(self.root, probe_id);
        let want = ref_find_metadata(self.root, probe_id);
        assert_eq!(got, want, "{label} find({probe_id})");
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
                let content = if self.rng.range(2) == 0 { "" } else { "corrupt\n" };
                fs::write(&p, content).unwrap();
                set_mtime_secs(&p, self.clock_sec);
            }
            79..=84 => self.tamper_indexes(),
            _ => self.probe_random(op_idx),
        }
    }
}

#[test]
fn index_stateful_pbt_12000_ops() {
    const SEEDS: u64 = 60;
    const OPS_PER_SEED: usize = 200;

    let mut total_ops = 0usize;
    for seed in 1..=SEEDS {
        let tmp = TempDir::new("idx-pbt");
        let mut env = PropEnv::new(tmp.path(), seed);
        for op_idx in 0..OPS_PER_SEED {
            total_ops += 1;
            env.step(op_idx);
        }
        let probe_ids: Vec<&str> = env.tracked.iter().take(3).map(|t| t.id.as_str()).collect();
        assert_all_apis_match(tmp.path(), &PROP_CWDS, &probe_ids);
    }
    assert!(total_ops >= 10_000, "ran {total_ops}");
}
