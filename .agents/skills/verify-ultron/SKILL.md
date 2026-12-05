---
name: verify-ultron
description: "Full pstack verification harness for Ultron: Launch, Doctor, Drive, Evidence, Cleanup, Helpers, and feature maps proving CLI flags, claude/agy launchers, orchestrator write-gate, verifier-receipt gate, and RLM TUI surfaces."
---

# Verify Ultron

Run as an independent verifier (different model family from the author, or via `await rlm.verify_swarm()`) before returning `PASS`, `PASS+NOTES`, or `FAIL`. Feature maps live under `features/`.

## Launch

Build the real release binary and confirm it starts cleanly:

```bash
cargo build --release --locked -p ultron-agent --bin ultron
./target/release/ultron --version
```

## Doctor

Fail fast if the workspace or environment cannot support real-surface verification:

```bash
git rev-parse HEAD HEAD^{tree} --absolute-git-dir
cargo clippy -p ultron-host -p ultron-interactive -p ultron-rlm-views -p ultron-session-core -p ultron-cli -- -D warnings
python3 -c "import sys; sys.path.insert(0, 'packages/coding-agent/src/ultron/rlm'); import pstack_verify, pstack_loops, goal_api; print('rlm-py ok')"
```

If Doctor fails, stop immediately and report `BLOCKED` with the failing check.

## Drive

Select the relevant `features/*.md` files for the diff and drive the real binary (`./target/release/ultron`):

1. **CLI & launchers (`features/orchestrator-mode.md`):**
   - `./target/release/ultron claude --print-config --orchestrator`
   - `./target/release/ultron agy --print-config --orchestrator`
   - `./target/release/ultron --no-orchestrator --help`
2. **Verifier & merge gates (`features/verifier-and-merge-gates.md`):**
   - `cargo test -p ultron-session-core --lib verifier_receipt`
   - Live Python smoke of `rlm.write_verifier_receipt`, `rlm.check_verifier_receipt`, and `patchId` rebase carry-forward in a temp git repo.
3. **RLM panel & interactive TUI (`features/rlm-panel-and-focus.md`):**
   - `cargo test -p ultron-rlm-views`
   - `cargo test -p ultron-interactive --lib rlm`

## Evidence

Capture exact command lines, exit codes, and concrete outputs (config JSON excerpts, receipt JSON, test pass counts). Record the receipt via:

```python
rlm.write_verifier_receipt("PASS", evidence="...", verifier_model=state["models"]["judgment"])
```

The receipt at `<git_dir>/ultron-review/verifier-receipt.json` stores `head`, `tree`, `patchId`, `verdict`, `verifierModel`, and `evidence`.

## Cleanup

Remove any temporary git repos or scratch tmux sessions created during verification. Verify `git status --short` is unchanged by the verifier run.

## Helpers

- `rlm.verify_swarm(target="HEAD")` — fans out `verify-gates`, `verify-live`, and `verify-diff` in parallel and writes the combined receipt.
- `rlm.check_verifier_receipt()` — confirms a valid receipt matches by `head`, `tree`, or `patchId`.
- Daily upkeep: schedule `maintain-verification-skill` to diff recent commits against `features/*.md`.
