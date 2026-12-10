//! A damaged `index.v2` must never panic the store; it is discarded and the index rebuilt from the event log.

#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]
use std::fs;
use std::path::Path;

use memory_log::{MemoryStore, NewEvent, SearchHit};
use serde_json::{Map, Value};
use tempfile::tempdir;

const CASES: u64 = 600;
const WORDS: &[&str] = &[
    "lisbon", "alfama", "tram", "café", "日本", "rust", "index", "delta", "page", "zeta",
];
const QUERIES: &[&str] = &[
    "lisbon",
    "tram café",
    "日本 rust",
    "zeta delta page",
    "index",
    "nowhere",
];

fn event(n: usize) -> NewEvent {
    let text = (0..1 + n % 9)
        .map(|i| WORDS[(n * 7 + i * 3) % WORDS.len()])
        .collect::<Vec<_>>()
        .join(" ");
    let mut meta = Map::new();
    if n % 5 == 0 {
        meta.insert("document_id".into(), Value::String(format!("doc-{}", n % 3)));
    }
    NewEvent {
        ts_ms: 1_000 + n as i64,
        role: "user".into(),
        kind: if n % 11 == 10 { "tombstone" } else { "message" }.into(),
        text,
        meta,
    }
}

fn build_store(root: &Path) {
    let mut store = MemoryStore::open(root).unwrap();
    for n in 0..120 {
        store.append(["s-a", "s-b", "s-c"][n % 3], event(n)).unwrap();
    }
    store.save_index().unwrap();
}

fn results(store: &MemoryStore) -> Vec<Vec<(String, u64, u64)>> {
    let key = |hits: Vec<SearchHit>| {
        hits.into_iter()
            .map(|hit| (hit.session_id, hit.seq, hit.score.to_bits()))
            .collect()
    };
    QUERIES
        .iter()
        .flat_map(|query| {
            [
                key(store.sessions_search(query, None, 20)),
                key(store.sessions_search(query, Some("s-b"), 20)),
            ]
        })
        .collect()
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % bound as u64) as usize
    }
}

fn damage(rng: &mut Rng, pristine: &[u8]) -> Vec<u8> {
    let mut bytes = pristine.to_vec();
    match rng.below(3) {
        0 => bytes.truncate(rng.below(pristine.len())),
        1 => {
            for _ in 0..1 + rng.below(4) {
                let at = rng.below(bytes.len());
                bytes[at] ^= 1 << rng.below(8);
            }
        }
        _ => {
            let at = pristine.len() - 1 - rng.below(pristine.len().min(96));
            bytes[at] ^= 1 << rng.below(8);
        }
    }
    bytes
}

#[test]
fn damaged_snapshot_is_rebuilt_without_panicking() {
    let base = tempdir().unwrap();
    let pristine_root = base.path().join("pristine");
    build_store(&pristine_root);
    let expected = results(&MemoryStore::open(&pristine_root).unwrap());
    assert!(
        expected.iter().any(|hits| hits.len() > 3),
        "the corpus must produce real hits"
    );
    let pristine = fs::read(pristine_root.join("index.v2")).unwrap();

    let mut rng = Rng(7);
    for case in 0..CASES {
        let root = base.path().join(format!("case-{case}"));
        copy_dir(&pristine_root, &root);
        let damaged = damage(&mut rng, &pristine);
        fs::write(root.join("index.v2"), &damaged).unwrap();

        let store = MemoryStore::open(&root).unwrap();
        assert_eq!(
            results(&store),
            expected,
            "case {case}: search after a damaged index.v2"
        );
        drop(store);
        assert_eq!(
            results(&MemoryStore::open(&root).unwrap()),
            expected,
            "case {case}: search after reopening the rebuilt index"
        );
        assert!(
            !root.join("index.bin").exists(),
            "case {case}: index.bin must never be written"
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
