//! The kernel strip of an idle session (no cell yet) reads `kernels ················ 0/16`, as the TypeScript
//! footer draws it from the session's `rlm.pool` (crates/lanes/fixtures/idle-pool.json, recorded from
//! `createUltronRlmTool(...).poolStats()` and `renderKernelStrip`). The pool reporting 0 live kernels is checked in
//! crates/lanes/tests/idle_pool.rs and crates/session-core/tests/idle_kernel_count.rs.

use rlm_views::graph::render_kernel_strip;
use rlm_views::visualizer::{RlmSnapshot, RlmStyle, parse_pool};
use ultron_json::JsonValue as Value;

#[test]
fn idle_kernel_strip_matches_ts() {
    let fixture: Value =
        ultron_json::parse(include_str!("../../lanes/fixtures/idle-pool.json")).unwrap();
    let idle = fixture.get("idle").unwrap();
    let snapshot = RlmSnapshot {
        pool: parse_pool(idle.get("stats").unwrap()),
        ..RlmSnapshot::default()
    };
    assert_eq!(
        render_kernel_strip(&snapshot, 80, &RlmStyle::plain()).as_deref(),
        idle.get("strip").and_then(Value::as_str)
    );
}
