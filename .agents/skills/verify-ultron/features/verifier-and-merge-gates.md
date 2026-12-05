# Feature: Verifier Receipts, Swarm & Merge Gates

## Entry point
- `rlm.write_verifier_receipt`, `rlm.check_verifier_receipt`, `rlm.verify_swarm`, `rlm.merge(..., require_verifier=...)` (`packages/coding-agent/src/ultron/rlm/runtime.py`, `pstack_verify.py`)
- `gh pr merge` hard gate (`crates/session-core/src/situational_skills.rs`)

## Happy path
1. Without `<git_dir>/ultron-review/verifier-receipt.json`, `gh pr merge` and `rlm.merge(..., require_verifier=True)` refuse with an actionable error.
2. Writing a `PASS` or `PASS+NOTES` receipt with `head`, `tree`, `patchId`, `verifierModel`, and `evidence` unblocks both gates.
3. A clean rebase onto a new base (new `head` and `tree`, identical `git patch-id --stable`) carries the verifier receipt forward without re-running the full swarm.

## Edge states
- `verdict: "FAIL"` or empty `verifierModel` is rejected.
- Any diff adding `#[allow(`, `#[ignore]`, `eslint-disable`, `# noqa`, `type: ignore`, or `@ts-ignore` emits a `[countersign]` warning before shipping.

## Assertions
- `cargo test -p ultron-session-core --lib verifier_receipt` passes (including `patchId` carry-forward).
- Python test of `pstack_verify.check_verifier_receipt` passes for `head`, `tree`, and `patchId` matches.
