//! Replays `crates/compaction/fixtures/compaction.json`, recorded from the TypeScript compaction
//! module by `fixtures/generate.mjs`, and requires identical decisions, requests and results.

use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use ai_types::transcript::ContextUsageEstimate;
use ai_types::{AssistantMessage, Model, Usage};
use compaction::{
    BranchSummaryError,
    BranchSummaryOptions,
    CompactOptions,
    CompactionPreparation,
    CompactionSettings,
    FileOperations,
    OrderedSet,
    SummaryRequest,
    collect_entries_for_branch_summary,
    compact,
    compute_file_lists,
    estimate_context_tokens,
    estimate_projected_context_tokens,
    estimate_tokens,
    find_cut_point,
    find_turn_start_index,
    format_file_operations,
    generate_branch_summary,
    prepare_branch_entries,
    prepare_compaction,
    serialize_conversation,
    should_compact,
};
use session_file::{Env, Leaf, SessionManager, build_session_projection};
use session_journal::context::convert_to_llm;
use ultron_json::{JsonDecode, JsonEncode, JsonMap, JsonValue, parse};

fn load_fixture() -> JsonValue {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/compaction.json");
    let text = std::fs::read_to_string(path).expect("read compaction fixture");
    parse(&text).expect("parse compaction fixture")
}

/// Polls a future whose model calls complete immediately.
fn block_on<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    let mut ctx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut ctx) {
            return value;
        }
    }
}

fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value.get(key).unwrap_or(&JsonValue::Null)
}

fn as_u64(value: &JsonValue) -> u64 {
    value.as_u64().unwrap()
}

fn as_index(value: &JsonValue) -> Option<usize> {
    (value.as_i64().unwrap() >= 0).then(|| value.as_u64().unwrap() as usize)
}

fn estimate_json(estimate: &ContextUsageEstimate) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("tokens".into(), estimate.tokens.into());
    map.insert("usageTokens".into(), estimate.usage_tokens.into());
    map.insert("trailingTokens".into(), estimate.trailing_tokens.into());
    map.insert(
        "lastUsageIndex".into(),
        estimate
            .last_usage_index
            .map_or(JsonValue::Null, JsonValue::from),
    );
    JsonValue::Object(map)
}

fn ops_json(ops: &FileOperations) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("read".into(), ops.read.to_json());
    map.insert("written".into(), ops.written.to_json());
    map.insert("edited".into(), ops.edited.to_json());
    JsonValue::Object(map)
}

fn entries_of(case: &JsonValue) -> Vec<JsonValue> {
    field(case, "entries").as_array().unwrap().clone()
}

fn prep_json(prepared: CompactionPreparation) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("firstKeptEntryId".into(), prepared.first_kept_entry_id.into());
    map.insert(
        "messagesToSummarize".into(),
        JsonValue::Array(prepared.messages_to_summarize),
    );
    map.insert(
        "turnPrefixMessages".into(),
        JsonValue::Array(prepared.turn_prefix_messages),
    );
    map.insert("isSplitTurn".into(), prepared.is_split_turn.into());
    map.insert("tokensBefore".into(), prepared.tokens_before.into());
    map.insert(
        "previousSummary".into(),
        prepared
            .previous_summary
            .map_or(JsonValue::Null, JsonValue::from),
    );
    map.insert("fileOps".into(), ops_json(&prepared.file_ops));
    JsonValue::Object(map)
}

#[test]
fn token_estimates_match_ts() {
    let fixture = load_fixture();
    for (name, case) in field(&fixture, "decisions").as_object().unwrap() {
        let entries = entries_of(case);
        let projection = build_session_projection(&entries, Leaf::Last);
        let tokens: Vec<u64> = projection.messages.iter().map(estimate_tokens).collect();
        assert_eq!(
            tokens.to_json(),
            *field(case, "messageTokens"),
            "{name} projected message tokens"
        );

        let raw: Vec<JsonValue> = entries
            .iter()
            .filter(|entry| field(entry, "type").as_str() == Some("message"))
            .map(|entry| field(entry, "message").clone())
            .collect();
        let raw_tokens: Vec<u64> = raw.iter().map(estimate_tokens).collect();
        assert_eq!(
            raw_tokens.to_json(),
            *field(case, "rawMessageTokens"),
            "{name} raw message tokens"
        );
        assert_eq!(
            estimate_json(&estimate_context_tokens(&projection.messages)),
            *field(case, "contextEstimate"),
            "{name} context estimate"
        );
        assert_eq!(
            estimate_json(&estimate_projected_context_tokens(&projection, &entries)),
            *field(case, "projectedEstimate"),
            "{name} projected estimate"
        );
    }
}

#[test]
fn serialized_conversations_match_ts() {
    let fixture = load_fixture();
    for (name, case) in field(&fixture, "decisions").as_object().unwrap() {
        let messages: Vec<JsonValue> = entries_of(case)
            .iter()
            .filter(|entry| field(entry, "type").as_str() == Some("message"))
            .map(|entry| field(entry, "message").clone())
            .collect();
        assert_eq!(
            serialize_conversation(&convert_to_llm(&messages)),
            field(case, "serialized").as_str().unwrap(),
            "{name}"
        );
    }
}

#[test]
fn cut_points_match_ts() {
    let fixture = load_fixture();
    for (name, case) in field(&fixture, "decisions").as_object().unwrap() {
        let entries = entries_of(case);
        for cut in field(case, "cutPoints").as_array().unwrap() {
            let keep = as_u64(field(cut, "keep"));
            let got = find_cut_point(&entries, 0, entries.len(), keep);
            let want = field(cut, "result");
            assert_eq!(
                got.first_kept_entry_index as u64,
                as_u64(field(want, "firstKeptEntryIndex")),
                "{name} keep {keep}"
            );
            assert_eq!(
                got.turn_start_index,
                as_index(field(want, "turnStartIndex")),
                "{name} keep {keep}"
            );
            assert_eq!(
                got.is_split_turn,
                field(want, "isSplitTurn").as_bool().unwrap(),
                "{name} keep {keep}"
            );
        }

        let turn_starts: Vec<Option<usize>> = field(case, "turnStarts")
            .as_array()
            .unwrap()
            .iter()
            .map(as_index)
            .collect();
        let got: Vec<Option<usize>> = (0..entries.len())
            .map(|idx| find_turn_start_index(&entries, idx, 0))
            .collect();
        assert_eq!(got, turn_starts, "{name} turn starts");
    }
}

#[test]
fn preparations_match_ts() {
    let fixture = load_fixture();
    for (name, case) in field(&fixture, "decisions").as_object().unwrap() {
        let entries = entries_of(case);
        for prep in field(case, "preparations").as_array().unwrap() {
            let keep = as_u64(field(prep, "keep"));
            let settings = CompactionSettings {
                enabled: true,
                reserve_tokens: 16384,
                keep_recent_tokens: keep,
            };
            let got = prepare_compaction(&entries, settings)
                .map(prep_json)
                .unwrap_or(JsonValue::Null);
            assert_eq!(got, *field(prep, "prep"), "{name} keep {keep}");
        }
    }
}

#[test]
fn branch_preparations_match_ts() {
    let fixture = load_fixture();
    for (name, case) in field(&fixture, "decisions").as_object().unwrap() {
        let entries = entries_of(case);
        for want in field(case, "branchPrep").as_array().unwrap() {
            let budget = field(want, "budget").as_i64().unwrap();
            let got = prepare_branch_entries(&entries, budget);
            let mut map = JsonMap::new();
            map.insert("budget".into(), budget.into());
            map.insert("messages".into(), JsonValue::Array(got.messages));
            map.insert("totalTokens".into(), got.total_tokens.into());
            map.insert("fileOps".into(), ops_json(&got.file_ops));
            assert_eq!(&JsonValue::Object(map), want, "{name} budget {budget}");
        }
    }
}

#[test]
fn branch_budget_keeps_summaries() {
    let fixture = load_fixture();
    for case in field(&fixture, "summaryBudget").as_array().unwrap() {
        let budget = field(case, "budget").as_i64().unwrap();
        let got = prepare_branch_entries(&entries_of(case), budget);
        assert_eq!(
            JsonValue::Array(got.messages),
            *field(case, "messages"),
            "budget {budget}"
        );
    }
}

#[test]
fn should_compact_and_file_lists() {
    let fixture = load_fixture();
    for case in field(&fixture, "shouldCompact").as_array().unwrap() {
        let settings = CompactionSettings {
            enabled: field(case, "enabled").as_bool().unwrap(),
            reserve_tokens: as_u64(field(case, "reserve")),
            keep_recent_tokens: 1,
        };
        assert_eq!(
            should_compact(
                as_u64(field(case, "tokens")),
                as_u64(field(case, "window")),
                &settings
            ),
            field(case, "result").as_bool().unwrap(),
            "{case}"
        );
    }

    for case in field(&fixture, "fileLists").as_array().unwrap() {
        let read_set = |key: &str| -> OrderedSet<String> {
            field(field(case, "ops"), key)
                .as_array()
                .unwrap()
                .iter()
                .map(|val| val.as_str().unwrap().to_string())
                .collect()
        };
        let ops = FileOperations {
            read: read_set("read"),
            written: read_set("written"),
            edited: read_set("edited"),
        };

        let (read, modified) = compute_file_lists(&ops);
        let mut lists = JsonMap::new();
        lists.insert("readFiles".into(), read.to_json());
        lists.insert("modifiedFiles".into(), modified.to_json());

        assert_eq!(JsonValue::Object(lists), *field(case, "lists"));
        assert_eq!(
            format_file_operations(&read, &modified),
            field(case, "formatted").as_str().unwrap()
        );
    }
}

/// A scripted model: records each request as upstream's `streamFn` saw it and replays the
/// recorded responses.
fn scripted(
    responses: &[JsonValue],
    requests: &mut Vec<JsonValue>,
) -> impl FnMut(SummaryRequest) -> std::future::Ready<AssistantMessage> {
    let responses: Vec<AssistantMessage> = responses
        .iter()
        .map(|raw| AssistantMessage::from_json(raw).unwrap())
        .collect();
    move |request: SummaryRequest| {
        let mut options = JsonMap::new();
        options.insert("maxTokens".into(), request.max_tokens.into());
        if let Some(reasoning) = &request.reasoning {
            options.insert("reasoning".into(), reasoning.clone().into());
        }
        options.insert("apiKey".into(), "key".into());
        options.insert(
            "sessionId".into(),
            request.session_id.as_deref().unwrap_or("<fresh>").into(),
        );
        options.insert("cacheRetention".into(), "none".into());

        let mut recorded = JsonMap::new();
        recorded.insert("context".into(), request.context.to_json());
        recorded.insert("options".into(), JsonValue::Object(options));
        requests.push(JsonValue::Object(recorded));

        std::future::ready(responses[(requests.len() - 1).min(responses.len() - 1)].clone())
    }
}

/// Upstream requests without the model id, with option keys in a fixed order.
fn recorded_requests(case: &JsonValue) -> Vec<JsonValue> {
    field(case, "requests")
        .as_array()
        .unwrap()
        .iter()
        .map(|req| {
            let opts = field(req, "options");
            let mut options = JsonMap::new();
            options.insert("maxTokens".into(), field(opts, "maxTokens").clone());
            if let Some(reasoning) = opts.get("reasoning") {
                options.insert("reasoning".into(), reasoning.clone());
            }
            for key in ["apiKey", "sessionId", "cacheRetention"] {
                options.insert(key.into(), field(opts, key).clone());
            }
            assert_eq!(field(req, "model").as_str(), Some("sum-1"));

            let mut out = JsonMap::new();
            out.insert("context".into(), field(req, "context").clone());
            out.insert("options".into(), JsonValue::Object(options));
            JsonValue::Object(out)
        })
        .collect()
}

fn usage_of(value: &JsonValue) -> Usage {
    Usage::from_json(value).unwrap()
}

#[test]
fn compact_requests_and_results_match_ts() {
    let fixture = load_fixture();
    let now = field(&fixture, "now").as_i64().unwrap();

    for case in field(&fixture, "compactCases").as_array().unwrap() {
        let name = field(case, "name").as_str().unwrap();
        let transcript_key = field(case, "transcript").as_str().unwrap();
        let entries = entries_of(field(field(&fixture, "decisions"), transcript_key));
        let settings = CompactionSettings {
            enabled: true,
            reserve_tokens: as_u64(field(case, "reserveTokens")),
            keep_recent_tokens: as_u64(field(case, "keep")),
        };
        let prep = prepare_compaction(&entries, settings).unwrap();
        let model = Model::from_json(field(case, "model")).unwrap();
        let options = CompactOptions {
            model: &model,
            custom_instructions: field(case, "customInstructions").as_str(),
            thinking_level: field(case, "thinkingLevel").as_str(),
            session_id: field(case, "sessionId").as_str(),
            now_ms: now,
        };

        let mut requests = Vec::new();
        let result = block_on(compact(
            &prep,
            &options,
            scripted(field(case, "responses").as_array().unwrap(), &mut requests),
        ));
        assert_eq!(requests, recorded_requests(case), "{name} requests");

        let outcome = field(case, "outcome");
        match (result, outcome.get("ok")) {
            (Ok(got), Some(want)) => {
                assert_eq!(got.summary, field(want, "summary").as_str().unwrap(), "{name}");
                assert_eq!(
                    got.first_kept_entry_id,
                    field(want, "firstKeptEntryId").as_str().unwrap(),
                    "{name}"
                );
                assert_eq!(got.tokens_before, as_u64(field(want, "tokensBefore")), "{name}");
                assert_eq!(got.usage, usage_of(field(want, "usage")), "{name}");
                assert_eq!(
                    got.read_files.to_json(),
                    *field(field(want, "details"), "readFiles"),
                    "{name}"
                );
                assert_eq!(
                    got.modified_files.to_json(),
                    *field(field(want, "details"), "modifiedFiles"),
                    "{name}"
                );
            }
            (Err(error), None) => {
                assert_eq!(error, field(outcome, "error").as_str().unwrap(), "{name}");
            }
            (got, _) => panic!("{name}: outcome {got:?} differs from {outcome}"),
        }
    }
}

struct FixedEnv;

impl Env for FixedEnv {
    fn now_ms(&mut self) -> i64 {
        0
    }
    fn random_uuid(&mut self) -> String {
        "00000000-0000-4000-8000-000000000000".to_string()
    }
    fn session_id(&mut self) -> String {
        "session".to_string()
    }
    fn agent_dir(&self) -> String {
        "/nonexistent-agent-dir".to_string()
    }
    fn home(&self) -> String {
        session_file::SystemEnv.home()
    }
    fn cwd(&self) -> String {
        session_file::SystemEnv.cwd()
    }
}

#[test]
fn branch_collection_matches_ts() {
    let fixture = load_fixture();
    let mut header = JsonMap::new();
    header.insert("type".into(), "session".into());
    header.insert("version".into(), 3i64.into());
    header.insert("id".into(), "s".into());
    header.insert("timestamp".into(), "2025-01-01T00:00:00.000Z".into());
    header.insert("cwd".into(), "/w".into());

    let mut file = vec![JsonValue::Object(header)];
    file.extend(field(&fixture, "tree").as_array().unwrap().iter().cloned());
    let session = SessionManager::in_memory(Box::new(FixedEnv), "/w", None, Some(file)).unwrap();

    for case in field(&fixture, "collect").as_array().unwrap() {
        let (entries, ancestor) = collect_entries_for_branch_summary(
            &session,
            field(case, "from").as_str(),
            field(case, "to").as_str().unwrap(),
        );
        let expected = field(case, "result");
        assert_eq!(
            JsonValue::Array(entries),
            *field(expected, "entries"),
            "{case}"
        );
        assert_eq!(
            ancestor.map_or(JsonValue::Null, JsonValue::from),
            *field(expected, "commonAncestorId"),
            "{case}"
        );
    }
}

#[test]
fn branch_summary_requests_match_ts() {
    let fixture = load_fixture();
    let now = field(&fixture, "now").as_i64().unwrap();
    let empty_array = JsonValue::Array(Vec::new());

    for case in field(&fixture, "branchCases").as_array().unwrap() {
        let name = field(case, "name").as_str().unwrap();
        let model = Model::from_json(field(case, "model")).unwrap();
        let options = BranchSummaryOptions {
            model: &model,
            custom_instructions: field(case, "customInstructions").as_str(),
            replace_instructions: field(case, "replaceInstructions")
                .as_bool()
                .unwrap_or(false),
            reserve_tokens: field(case, "reserveTokens").as_u64().unwrap_or(16384),
            now_ms: now,
        };

        let mut requests = Vec::new();
        let entries = entries_of(case);
        let result = block_on(generate_branch_summary(
            &entries,
            &options,
            scripted(field(case, "responses").as_array().unwrap(), &mut requests),
        ));
        assert_eq!(requests, recorded_requests(case), "{name} requests");

        let want = field(case, "outcome");
        match result {
            Ok(got) => {
                assert_eq!(got.summary, field(want, "summary").as_str().unwrap(), "{name}");
                assert_eq!(got.usage, want.get("usage").map(usage_of), "{name}");
                assert_eq!(
                    got.read_files.to_json(),
                    *want.get("readFiles").unwrap_or(&empty_array),
                    "{name}"
                );
                assert_eq!(
                    got.modified_files.to_json(),
                    *want.get("modifiedFiles").unwrap_or(&empty_array),
                    "{name}"
                );
            }
            Err(BranchSummaryError::Aborted) => {
                assert_eq!(field(want, "aborted").as_bool(), Some(true), "{name}");
            }
            Err(BranchSummaryError::Failed(error)) => {
                assert_eq!(field(want, "error").as_str(), Some(error.as_str()), "{name}");
            }
        }
    }
}
