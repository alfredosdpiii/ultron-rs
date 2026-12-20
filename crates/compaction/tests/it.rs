//! Integration tests for `compaction` as a single test binary.

#[path = "bug_summary.rs"]
mod bug_summary;
#[path = "fixture.rs"]
mod fixture;
#[path = "overflow.rs"]
mod overflow;
#[path = "pbt_compaction.rs"]
mod pbt_compaction;
#[path = "recalled_memory.rs"]
mod recalled_memory;
#[path = "upstream.rs"]
mod upstream;
