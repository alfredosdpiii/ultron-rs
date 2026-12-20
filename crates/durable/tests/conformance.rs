//! Replays the upstream storage conformance cases (fixtures/generate.mjs) call by call against MemoryStorage, and
//! against the test model of the product's reopen-by-replay (`replay_support`, reopened after every commit), and
//! requires the same results and the same error names and messages as upstream's MemoryStorage and reopened file
//! backend.

use crate::replay_support;

use durable::{
    ConversationId, ConversationQuery, ConversationRecord, Cursor, DocumentAddress, DocumentId,
    DocumentPoint, DocumentQuery, DocumentRecord, EntryId, EntryQuery, EntryRecord, MemoryStorage,
    Page, Seq, Storage, StorageError, StorageWrite, StoredDocument, StoredEntry, SubmissionId,
    SubmissionQuery, SubmissionRecord, TaskId, TaskQuery, TaskRecord,
};
use replay_support::ReplayLog;
use std::sync::LazyLock;
use ultron_json::{JsonDecode, JsonEncode, JsonValue as Value, json_object, parse};

type Result<T> = std::result::Result<T, StorageError>;

static FIXTURE: LazyLock<Value> = LazyLock::new(|| {
    parse(include_str!("../fixtures/storage-conformance.json")).expect("fixture parses")
});

fn arg<T: JsonDecode>(args: &[Value], index: usize) -> T {
    T::from_json(&args[index]).unwrap_or_else(|e| panic!("argument {index} {}: {e}", args[index]))
}

fn cursor(args: &[Value], index: usize) -> Option<Cursor> {
    arg::<Option<Cursor>>(args, index)
}

fn error_json(error: StorageError) -> Value {
    json_object!(
        "error" => json_object!(
            "name" => error.name(),
            "message" => error.message(),
        )
    )
}

fn out<T: JsonEncode>(result: Result<T>) -> Value {
    match result {
        Ok(value) => json_object!("ok" => value),
        Err(error) => error_json(error),
    }
}

fn out_unit(result: Result<()>) -> Value {
    match result {
        Ok(()) => json_object!("ok" => Value::Null),
        Err(error) => error_json(error),
    }
}

/// One recorded upstream call against `storage`, as `{ok}` or `{error: {name, message}}`.
fn call(storage: &mut impl Storage, method: &str, a: &[Value]) -> Value {
    let limit = |index: usize| arg::<usize>(a, index);
    match method {
        "commit" => out(storage.commit(arg(a, 0))),
        "mintId" => out(storage.mint_id()),
        "conversation" => out(storage.conversation(arg(a, 0))),
        "scanConversations" => {
            out(storage.scan_conversations(&arg(a, 0), limit(1), cursor(a, 2).as_ref()))
        }
        "entry" if a.len() == 1 => out(storage.entry(arg(a, 0))),
        "entry" => out(storage.visible_entry(arg::<ConversationId>(a, 0), arg::<EntryId>(a, 1))),
        "findLatestHeadMarker" => out(storage.find_latest_head_marker(arg(a, 0), arg(a, 1))),
        "scanEntries" => out(storage.scan_entries(&arg(a, 0), limit(1), cursor(a, 2).as_ref())),
        "task" => out(storage.task(arg::<TaskId>(a, 0))),
        "scanTasks" => out(storage.scan_tasks(&arg(a, 0), limit(1), cursor(a, 2).as_ref())),
        "submission" => out(storage.submission(arg::<SubmissionId>(a, 0))),
        "scanSubmissions" => {
            out(storage.scan_submissions(&arg(a, 0), limit(1), cursor(a, 2).as_ref()))
        }
        "submissionByRequest" => {
            out(storage.submission_by_request(arg(a, 0), &arg::<String>(a, 1)))
        }
        "findDocument" => out(storage.find_document(&arg(a, 0), arg::<DocumentPoint>(a, 1))),
        "document" => out(storage.document(arg::<DocumentId>(a, 0), arg::<DocumentPoint>(a, 1))),
        "scanDocuments" => out(storage.scan_documents(&arg(a, 0), limit(1), cursor(a, 2).as_ref())),
        "close" => out_unit(storage.close()),
        other => panic!("unknown storage method {other}"),
    }
}

/// The recorded result; a reopened file backend's closed error names the class that refused, here MemoryStorage.
fn expected(recorded: &Value) -> Value {
    match recorded.get("error") {
        Some(error)
            if error.get("message").and_then(Value::as_str) == Some("JsonlStorage is closed") =>
        {
            let name = error.get("name").cloned().unwrap_or(Value::Null);
            json_object!(
                "error" => json_object!(
                    "name" => name,
                    "message" => "MemoryStorage is closed",
                )
            )
        }
        Some(error) => json_object!("error" => error.clone()),
        None => {
            let ok = recorded.get("ok").cloned().unwrap_or(Value::Null);
            json_object!("ok" => ok)
        }
    }
}

fn replay(name: &str, backend: &str, mut storage: impl Storage) {
    let cases = FIXTURE.get("cases").and_then(Value::as_array).unwrap();
    let case = cases
        .iter()
        .find(|case| case.get("name").and_then(Value::as_str) == Some(name))
        .unwrap_or_else(|| panic!("fixture has no case {name:?}"));
    let calls = case
        .get(backend)
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{name}: no {backend} recording"));
    for (index, recorded) in calls.iter().enumerate() {
        let method = recorded.get("method").and_then(Value::as_str).unwrap();
        let args = recorded.get("args").and_then(Value::as_array).unwrap();
        let actual = call(&mut storage, method, args);
        assert_eq!(
            actual,
            expected(recorded),
            "{name} ({backend}): call {index} {method}({})",
            recorded.get("args").unwrap()
        );
    }
}

/// Upstream's `ReopeningStorage` (test/sqlite-storage.test.ts): every commit, failed or not, closes and reopens.
struct Reopening<S> {
    current: S,
    reopen: Box<dyn Fn() -> S>,
    closed: bool,
}

impl Reopening<MemoryStorage> {
    fn replaying() -> Self {
        let log = ReplayLog::default();
        Reopening::new(move || log.open())
    }
}

impl<S: Storage> Reopening<S> {
    fn new(reopen: impl Fn() -> S + 'static) -> Self {
        Reopening {
            current: reopen(),
            reopen: Box::new(reopen),
            closed: false,
        }
    }
}

impl<S: Storage> Storage for Reopening<S> {
    fn commit(&mut self, writes: Vec<StorageWrite>) -> Result<Seq> {
        let result = self.current.commit(writes);
        if !self.closed {
            self.current.close().expect("close");
            self.current = (self.reopen)();
        }
        result
    }
    fn mint_id(&mut self) -> Result<u64> {
        self.current.mint_id()
    }
    fn conversation(&self, id: ConversationId) -> Result<Option<ConversationRecord>> {
        self.current.conversation(id)
    }
    fn scan_conversations(
        &self,
        q: &ConversationQuery,
        l: usize,
        c: Option<&Cursor>,
    ) -> Result<Page<ConversationRecord>> {
        self.current.scan_conversations(q, l, c)
    }
    fn entry(&self, id: EntryId) -> Result<Option<StoredEntry>> {
        self.current.entry(id)
    }
    fn visible_entry(
        &self,
        conversation_id: ConversationId,
        id: EntryId,
    ) -> Result<Option<StoredEntry>> {
        self.current.visible_entry(conversation_id, id)
    }
    fn find_latest_head_marker(
        &self,
        id: ConversationId,
        at: Option<EntryId>,
    ) -> Result<Option<EntryRecord>> {
        self.current.find_latest_head_marker(id, at)
    }
    fn scan_entries(
        &self,
        q: &EntryQuery,
        l: usize,
        c: Option<&Cursor>,
    ) -> Result<Page<EntryRecord>> {
        self.current.scan_entries(q, l, c)
    }
    fn task(&self, id: TaskId) -> Result<Option<TaskRecord>> {
        self.current.task(id)
    }
    fn scan_tasks(&self, q: &TaskQuery, l: usize, c: Option<&Cursor>) -> Result<Page<TaskRecord>> {
        self.current.scan_tasks(q, l, c)
    }
    fn submission(&self, id: SubmissionId) -> Result<Option<SubmissionRecord>> {
        self.current.submission(id)
    }
    fn scan_submissions(
        &self,
        q: &SubmissionQuery,
        l: usize,
        c: Option<&Cursor>,
    ) -> Result<Page<SubmissionRecord>> {
        self.current.scan_submissions(q, l, c)
    }
    fn submission_by_request(
        &self,
        id: ConversationId,
        request_id: &str,
    ) -> Result<Option<SubmissionRecord>> {
        self.current.submission_by_request(id, request_id)
    }
    fn find_document(
        &self,
        address: &DocumentAddress,
        at: DocumentPoint,
    ) -> Result<Option<DocumentRecord>> {
        self.current.find_document(address, at)
    }
    fn document(&self, id: DocumentId, at: DocumentPoint) -> Result<Option<StoredDocument>> {
        self.current.document(id, at)
    }
    fn scan_documents(
        &self,
        q: &DocumentQuery,
        l: usize,
        c: Option<&Cursor>,
    ) -> Result<Page<DocumentRecord>> {
        self.current.scan_documents(q, l, c)
    }
    fn close(&mut self) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.current.close()
    }
}

macro_rules! conformance {
    ($([$memory:ident, $replay:ident] => $name:literal),* $(,)?) => {
        $(#[test]
        fn $memory() {
            replay($name, "memory", MemoryStorage::new());
        }

        #[test]
        fn $replay() {
            replay($name, "jsonlReopen", Reopening::replaying());
        })*

        #[test]
        fn all_cases_replay_on_all_backends() {
            let names: Vec<&str> = FIXTURE
                .get("cases")
                .and_then(Value::as_array)
                .unwrap()
                .iter()
                .map(|c| c.get("name").and_then(Value::as_str).unwrap())
                .collect();
            assert_eq!(names, vec![$($name),*]);
        }
    };
}

conformance!(
    [memory_reserves_id_1_for_the,
        replay_reserves_id_1_for_the]
        => "reserves ID 1 for the immutable root conversation",
    [memory_commits_mixed_table_writes,
        replay_commits_mixed_table_writes]
        => "commits mixed table writes atomically and rolls all of them back on failure",
    [memory_detaches_retained_writes,
        replay_detaches_retained_writes]
        => "detaches retained writes and every returned record",
    [memory_detaches_prototype_like,
        replay_detaches_prototype_like]
        => "detaches prototype-like JSON keys without changing object prototypes",
    [memory_indexes_entries_committed,
        replay_indexes_entries_committed]
        => "indexes entries committed out of ID order",
    [memory_continues_an_entry_cursor,
        replay_continues_an_entry_cursor]
        => "continues an entry cursor below its last item after a newer commit",
    [memory_paginates_conversations_by,
        replay_paginates_conversations_by]
        => "paginates conversations by opaque cursor in ascending ID order",
    [memory_filters_and_pages,
        replay_filters_and_pages]
        => "filters and pages conversations by durable owner edges",
    [memory_scans_deep_fork_history,
        replay_scans_deep_fork_history]
        => "scans deep fork history newest-first through every ancestor cap",
    [memory_scans_tables_in_either_id,
        replay_scans_tables_in_either_id]
        => "scans tables in either ID order and continues a cursor in its order",
    [memory_replaces_complete_task,
        replay_replaces_complete_task]
        => "replaces complete task records and pages filtered task scans",
    [memory_stores_owners_and_scans,
        replay_stores_owners_and_scans]
        => "stores owners and scans waiting and completing tasks by status",
    [memory_indexes_request_ids_per,
        replay_indexes_request_ids_per]
        => "indexes request IDs per conversation and replaces complete submission records",
    [memory_stores_passive_write,
        replay_stores_passive_write]
        => "stores passive write submissions without input-only lifecycle states",
    [memory_reconstructs_rewindable,
        replay_reconstructs_rewindable]
        => "reconstructs rewindable documents and preserves half-open incarnations",
    [memory_streams_long_document_tails,
        replay_streams_long_document_tails]
        => "streams long document tails across root replacement deltas",
    [memory_copies_stored_document,
        replay_copies_stored_document]
        => "copies stored document bases independently and rejects ambiguous sources",
    [memory_uses_bases_for_version,
        replay_uses_bases_for_version]
        => "uses bases for version transitions and rejects historical reads of current-only documents",
    [memory_indexes_logical_addresses,
        replay_indexes_logical_addresses]
        => "indexes logical addresses and exact-scope scans independently",
    [memory_keeps_document_lifecycle,
        replay_keeps_document_lifecycle]
        => "keeps document lifecycle failures atomic and gives create-plus-retire an empty lifetime",
    [memory_rolls_back_record_tables,
        replay_rolls_back_record_tables]
        => "rolls back record tables and secondary indexes when a document command fails",
    [memory_keeps_indexed_string,
        replay_keeps_indexed_string]
        => "keeps indexed string identities lossless",
    [memory_keeps_one_global_record_id,
        replay_keeps_one_global_record_id]
        => "keeps one global record ID namespace and rejects exhausted ID minting",
    [memory_rejects_every_operation,
        replay_rejects_every_operation]
        => "rejects every operation after close",
    [memory_reindexes_a_changed,
        replay_reindexes_a_changed]
        => "extra: a submission whose request ID changes leaves the old request ID unindexed",
);

/// Upstream stores lone UTF-16 surrogates; a Rust `String` cannot hold one, so `ultron_json` replaces it at the
/// JSON boundary instead of storing it lossily (the fixture maps such values to distinct supplementary code points).
#[test]
fn lone_surrogates_replaced_at_boundary() {
    let write = concat!(
        r#"{"type":"submission","value":{"id":4,"conversationId":1,"#,
        r#""requestId":"\ud800","type":"input","status":"queued"}}"#,
    );
    let parsed = ultron_json::from_json_str::<durable::StorageWrite>(write).unwrap();
    let durable::StorageWrite::Submission { value } = &parsed else {
        panic!("submission write")
    };
    assert_eq!(value.request_id.as_deref(), Some("\u{FFFD}"));
}
