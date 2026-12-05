---
name: verify-ultron
description: "Behavioral verification for Ultron: builds the real ultron binary and proves CLI flags, claude/agy launchers, orchestrator write-gate, verifier-receipt gate, and TUI modes on the real surface. Use when verifying any change in ultron-rs-prep/repo."
---

# Verify Ultron

Run this as an independent verifier (different model family from the author) before returning `PASS`, `PASS+NOTES`, or `FAIL`.

## 1. Build & lint affected crates

```bash
cargo clippy --workspace -- -D warnings   # or affected -p crates
cargo test -p ultron-host -p ultron-interactive -p ultron-resources -p ultron-claude-root -p ultron-session-core --lib
cargo build --release --locked -p ultron-agent --bin ultron
```

## 2. Exercise the real CLI surface (`./target/release/ultron`)

Verify load-bearing behavior against the compiled binary:

1. **CLI & launcher parity:**
   - `./target/release/ultron --version`
   - `./target/release/ultron claude --print-config --orchestrator` (verify `--orchestrator` propagates to `ultron mcp` and `<orchestrator>` is in the system prompt)
   - `./target/release/ultron agy --print-config --orchestrator` (verify `--orchestrator` propagates to `ULTRON_AGY_MCP_EXEC` and native `command(*)` / `write_file(*)` remain denied)
2. **TUI / interactive surface (when UI/modes changed):** Run the interactive test suite (`cargo test -p ultron-interactive --test it`) or drive the TUI in tmux to confirm `/mode` picker, status lines, and keybindings behave as a user sees them.
3. **Host guards (when hooks/guards changed):** Confirm `OrchestratorGuard` blocks root-lane repo writes while allowing `.ultron/workstream/` and worker lanes, and `gh pr merge` blocks without a matching `verifier-receipt.json`.

## 3. Record verifier receipt

Write `<git_dir>/ultron-review/verifier-receipt.json` with:
- `head`: `git rev-parse HEAD`
- `tree`: `git rev-parse HEAD^{tree}`
- `verdict`: `"PASS"` | `"PASS+NOTES"` | `"FAIL"`
- `verifierModel`: the model that ran this verification
- `evidence`: concise summary of commands run and real-surface outcomes
