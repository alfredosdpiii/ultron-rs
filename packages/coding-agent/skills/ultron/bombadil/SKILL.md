---
name: bombadil
description: "Property-based UI fuzzing for web browsers and terminal UIs (TUIs) with antithesishq/bombadil, integrated with Ultron's external verify store (~/.ultron/verify/<repo-id>/generative/ui-fuzz/)."
metadata:
  source: antithesishq/bombadil (https://github.com/antithesishq/bombadil)
---

# Bombadil UI Fuzzing

Bombadil (`antithesishq/bombadil`) runs property-based autonomous exploration against live web apps (`browser`) and terminal UIs (`terminal`), checking temporal invariants on every state transition and saving replayable traces on failure.

## External Verify Store Layout

Keep Bombadil manifests, specs, and trace outputs outside the target repo under `~/.ultron/verify/<repo-id>/generative/ui-fuzz/`:

- `generative/ui-fuzz/manifest.toml`: declares browser and terminal fuzz targets, commands, timeouts, and watch prefixes.
- `generative/ui-fuzz/specs/*.ts`: TypeScript property specifications checked on every observed UI state.
- `generative/ui-fuzz/traces/*.bin`: binary execution traces written by Bombadil for replay, shrinking, and inspection.
- `generative/ui-fuzz/traces/latest.json`: structured summary of the latest `ultron verify ui-fuzz` run.

## Example `manifest.toml`

```toml
[[target]]
name = "web-app"
driver = "browser"
origin = "http://127.0.0.1:4173"
spec = "specs/web-app.ts"
time_limit = "60s"
headless = true
exit_on_violation = true
watch_prefixes = ["apps/web/", "packages/ui/"]

[[target]]
name = "tui-app"
driver = "terminal"
command = ["cargo", "run", "-q", "--bin", "my-tui"]
spec = "specs/tui-app.ts"
time_limit = "45s"
columns = 100
rows = 40
watch_prefixes = ["crates/tui/"]
```

## CLI Workflow

1. **Run all matching targets:** `ultron verify ui-fuzz`
2. **Reproduce a failing target from its saved trace:** `ultron verify ui-fuzz --reproduce <target>`
3. **Shrink a failing trace to a minimal counterexample:** `ultron verify ui-fuzz --shrink <target>`
4. **Inspect a browser trace visually:** `bombadil browser inspect <trace>`
5. **Dump trace events and violated properties:** `bombadil trace <trace>`

## Exit Codes and Installation

- **Exit codes:** `0` pass (no property violations), `2` property violation found (trace persisted under `traces/`), `1` tool, launch, or configuration error.
- **Installation:** install the `bombadil` binary on `PATH`, or let Ultron fall back to `npx --yes @antithesishq/bombadil`.
