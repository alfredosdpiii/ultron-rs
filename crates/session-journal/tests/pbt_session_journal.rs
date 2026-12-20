//! Seeded stateful property tests for SessionRepo/Session append, fork, label, reopen,
//! codec round-trips, and torn-tail JSONL recovery.

use std::os::unix::fs::MetadataExt;

use crate::common::TempDir;
use session_journal::codec::{parse_transaction, serialize_transaction};
use session_journal::{ForkOptions, SessionRepo, TestClock, Write};
use ultron_json::{JsonValue as Value, json_object};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }
}

fn assert_reopen_matches(
    repo: &SessionRepo,
    meta: &session_journal::Metadata,
    expected_len: usize,
    seed: u64,
) {
    let reopened = repo.open(meta).unwrap();
    let entries = reopened.branch_entries("main").unwrap();
    assert_eq!(
        entries.len(),
        expected_len,
        "seed {seed}: reopened branch_entries length mismatch"
    );
}

fn verify_torn_tail_and_codec(
    repo: &SessionRepo,
    meta: &session_journal::Metadata,
    expected_len: usize,
    rng: &mut Rng,
    seed: u64,
) {
    let intact = std::fs::read(&meta.path).unwrap();
    let inode = std::fs::metadata(&meta.path).unwrap().ino();
    let torn_suffixes = [
        br#"[{"seq":99,"kind":"entry","#.as_slice(),
        br#"{"broken"#.as_slice(),
        br"[1, 2, ".as_slice(),
    ];
    let mut damaged = intact.clone();
    damaged.extend_from_slice(torn_suffixes[rng.below(torn_suffixes.len())]);
    std::fs::write(&meta.path, &damaged).unwrap();

    assert_reopen_matches(repo, meta, expected_len, seed);
    assert_eq!(
        std::fs::read(&meta.path).unwrap(),
        intact,
        "seed {seed}: torn tail not trimmed cleanly"
    );
    assert_eq!(
        std::fs::metadata(&meta.path).unwrap().ino(),
        inode,
        "seed {seed}: torn-tail recovery replaced inode instead of truncating in place"
    );

    let tx = vec![
        json_object!(
            "kind" => "value",
            "op" => "set",
            "namespace" => "ultron.session.name",
            "key" => "",
            "value" => format!("s-{seed}"),
            "seq" => 1,
        ),
        json_object!(
            "kind" => "value",
            "op" => "set",
            "namespace" => "ultron.custom",
            "key" => "k",
            "value" => Value::Array(vec![
                Value::from(1),
                Value::Bool(true),
                Value::Null,
                Value::from("café"),
            ]),
            "seq" => 2,
        ),
    ];
    let wire = serialize_transaction(&tx);
    assert_eq!(parse_transaction(&wire).unwrap(), tx);
}

fn run_journal_step(
    session: &mut session_journal::Session,
    appended: &mut Vec<String>,
    rng: &mut Rng,
    seed: u64,
    step: u32,
) {
    match rng.below(5) {
        0..=1 => {
            let msg = json_object!(
                "role" => "user",
                "content" => format!("msg-{seed}-{step}"),
                "timestamp" => i64::from(step),
            );
            appended.push(session.append_message("main", msg).unwrap());
        }
        2 => {
            let data = Some(json_object!("step" => step));
            appended.push(session.append_custom("main", "note", data).unwrap());
        }
        3 if !appended.is_empty() => {
            let target = appended[rng.below(appended.len())].clone();
            let lbl = (rng.below(2) == 0).then(|| format!("tag-{step}"));
            session.set_label(&target, lbl.as_deref()).unwrap();
            assert_eq!(session.label(&target), lbl);
        }
        _ => {
            let name = (rng.below(2) == 0).then(|| format!("session-{seed}-{step}"));
            session.set_name(name.as_deref()).unwrap();
            assert_eq!(session.name(), name);
        }
    }
}

fn run_journal_seed(seed: u64) {
    let mut rng = Rng::new(seed);
    let dir = TempDir::new("pbt-journal");
    let clock = TestClock::shared(1_790_000_000_000 + (seed as i64) * 1000, 1);
    let repo = SessionRepo::new(dir.path(), clock);
    let mut session = repo.create("/work", None, None).unwrap();
    session
        .commit(&[
            Write::set("ultron.branch.tip", "main", Value::Null),
            Write::set(
                "ultron.lane.config",
                "main",
                json_object!("kind" => "agent", "branch" => "main"),
            ),
            Write::set(
                "ultron.lane.state",
                "main",
                json_object!(
                    "currentOperationId" => Value::Null,
                    "lastOperationId" => Value::Null,
                    "inbox" => Value::Array(Vec::new()),
                ),
            ),
        ])
        .unwrap();

    let mut appended = Vec::new();
    for step in 0..30 {
        run_journal_step(&mut session, &mut appended, &mut rng, seed, step);
    }

    let meta = session.metadata().clone();
    let expected_len = session.branch_entries("main").unwrap().len();
    assert_eq!(expected_len, appended.len());

    if !appended.is_empty() {
        let fork_idx = rng.below(appended.len());
        let opts = ForkOptions::Branch {
            branch: "main".into(),
            entry_id: Some(appended[fork_idx].clone()),
            any_tree_entry: false,
            before: false,
        };
        let forked = repo.fork(&meta, &opts, None).unwrap();
        let forked_entries = forked.branch_entries("main").unwrap();
        assert_eq!(
            forked_entries.len(),
            fork_idx + 1,
            "seed {seed}: fork at index {fork_idx} kept wrong prefix length"
        );
    }
    drop(session);

    verify_torn_tail_and_codec(&repo, &meta, expected_len, &mut rng, seed);
}

#[test]
fn pbt_journal_state_machine() {
    for seed in 0..50_u64 {
        run_journal_seed(seed);
    }
}
