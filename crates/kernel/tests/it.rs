//! Integration test harness for `ultron-kernel`.

mod common;
mod traceback_support;

#[path = "base_env.rs"]
mod base_env;
#[path = "fixture.rs"]
mod fixture;
#[path = "ops.rs"]
mod ops;

#[path = "process.rs"]
mod process;
#[path = "repl_polish.rs"]
mod repl_polish;
#[path = "tree_memory.rs"]
mod tree_memory;

#[path = "review_post.rs"]
mod review_post;
#[path = "review_receipt.rs"]
mod review_receipt;
#[path = "spec_receipt.rs"]
mod spec_receipt;

#[path = "snapshot.rs"]
mod snapshot;
#[path = "snapshot_fixture.rs"]
mod snapshot_fixture;
#[path = "snapshot_key_store.rs"]
mod snapshot_key_store;
