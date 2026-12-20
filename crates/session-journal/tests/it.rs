//! Integration tests for `ultron-session-journal`.

mod common;

#[path = "all_messages_fixture.rs"]
mod all_messages_fixture;
#[path = "catalog.rs"]
mod catalog;
#[path = "codec_and_ids.rs"]
mod codec_and_ids;
#[path = "context_projectors.rs"]
mod context_projectors;

#[path = "index_equivalence.rs"]
mod index_equivalence;
#[path = "legacy_names.rs"]
mod legacy_names;
#[path = "listing_order.rs"]
mod listing_order;
#[path = "names_and_run.rs"]
mod names_and_run;

#[path = "search.rs"]
mod search;
#[path = "storage_fixture.rs"]
mod storage_fixture;
#[path = "torn_tail.rs"]
mod torn_tail;
#[path = "pbt_session_journal.rs"]
mod pbt_session_journal;
