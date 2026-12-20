//! A model of how the product's durable storage reopens (session-core `durable_store::open`): every commit is validated
//! by a `MemoryStorage` working copy and logged as JSON `{seq, writes}` (`durable_store::open` appends that record to the
//! session journal); a reopen replays the log into a fresh `MemoryStorage`, as `durable_store::open` replays the
//! journal.

#![allow(
    dead_code,
    reason = "shared test helper used across integration test binaries"
)]

use durable::{MemoryStorage, PreparedCommit, Seq, StorageWrite};
use std::sync::{Arc, Mutex, PoisonError};
use ultron_json::{JsonDecode, JsonEncode, JsonMap, JsonValue as Value, parse, stringify_exact};

/// The durable log every handle opened from it appends to.
#[derive(Clone, Default)]
pub struct ReplayLog(Arc<Mutex<Vec<String>>>);

impl ReplayLog {
    /// A handle over everything committed so far, as a fresh process would open it.
    pub fn open(&self) -> MemoryStorage {
        let mut memory = MemoryStorage::new();
        for record in self.0.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            let record = parse(record).expect("a logged commit parses");
            let writes_val = record.get("writes").expect("logged writes field");
            let writes: Vec<StorageWrite> =
                Vec::<StorageWrite>::from_json(writes_val).expect("logged writes");
            let seq = Seq(record
                .get("seq")
                .and_then(Value::as_u64)
                .expect("a logged seq"));

            let prepared = memory
                .prepare_commit(writes, Some(seq))
                .expect("a logged commit replays");
            memory.apply_commit(prepared);
        }
        let log = self.clone();
        memory.with_commit_sink(Box::new(move |prepared: &PreparedCommit| {
            let mut map = JsonMap::with_capacity(2);
            map.insert(String::from("seq"), prepared.seq.0.to_json());
            map.insert(String::from("writes"), prepared.writes.to_json());
            log.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(stringify_exact(&Value::Object(map)));
            Ok(())
        }))
    }
}
