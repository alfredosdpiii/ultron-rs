# Feature: Orchestrator Mode & Launchers

## Entry point
- Top-level `ultron --orchestrator` / `--no-orchestrator` (`crates/cli/src/args.rs`, `crates/cli/src/lib.rs`)
- `ultron claude --orchestrator` / `--no-orchestrator` (`crates/claude-root/src/launcher.rs`)
- `ultron agy --orchestrator` / `--no-orchestrator` (`crates/claude-root/src/agy_launcher.rs`)
- Runtime write gate: `crates/host/src/orchestrator_guard.rs`

## Happy path
1. With `--orchestrator` (or `"orchestrator": true` in settings), `ULTRON_ORCHESTRATOR=1` is set and `<orchestrator>` instructions are injected into the root system prompt.
2. Root-lane writes to repo files are blocked by `OrchestratorGuard`; writes to `<git_root>/.ultron/workstream/` and worker-lane writes succeed.
3. `ultron claude --print-config --orchestrator` passes `--orchestrator` to `ultron mcp`.
4. `ultron agy --print-config --orchestrator` propagates `--orchestrator` to `ULTRON_AGY_MCP_EXEC` and keeps native `command(*)` / `write_file(*)` denied.

## Edge states
- `--no-orchestrator` overrides `"orchestrator": true` in `settings.json`.
- `--keep-native-tools` on `ultron agy` still respects `"orchestrator": true` unless `--no-orchestrator` is passed.

## Assertions
- `ultron claude --print-config --orchestrator` exits 0 and includes `--orchestrator`.
- `ultron agy --print-config --orchestrator` exits 0 and includes `--orchestrator`.
- `cargo test -p ultron-host orchestrator_guard` passes.
