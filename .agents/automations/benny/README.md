# Benny (Ultron Automation Pack)

Ultron-native port of `pstack/automations/benny`: two standing automations running on `ultron-s` + `schedules` + Slack MCP against one issue channel.

## Architecture
1. **`triage-issue-reports.md`** — polls/triggers on new top-level Slack reports in the configured channel, traces the owning layer, dedupes the tracker, and posts **exactly one** in-thread reply with `[benny:bug]`, `[benny:performance]`, or `[benny:other]`.
2. **`reproduce-and-fix-issues.md`** — watches for trusted `[benny:bug]` / `[benny:performance]` markers, verifies whether a human or open PR already owns it (verifying existing PRs instead of competing), reproduces twice via `.agents/skills/verify-<app>/SKILL.md`, attempts one bounded root-cause fix + TDD, and opens a **draft PR only** when before/after proof passes.

## Shared Safety Rules (Fail Closed)
- Source Slack channel and root thread `ts` stay immutable for the entire run. Never post a root message to the source channel.
- Subagents (`rlm.spawn`) NEVER receive Slack write credentials or post to Slack; only the root automation session posts concise thread replies.
- Keep repo-specific config (`benny.yaml`, feature maps, routing maps) outside `.agents/automations/benny/` (e.g., `.agents/benny/config.yaml`) so pack updates never overwrite local config.
- Fail closed when channel coordinates, tracker access, `verify-<app>` harness, or feature map are missing.
- Draft PRs only (`gh pr create --draft`). Never merge or deploy.

## Registering on Ultron (`ultron-s` + `schedules`)

Copy `configuration.example.yaml` to `.agents/benny/config.yaml`, fill in your channel/tracker/harness paths, commit it, then register the two schedules in an Ultron REPL:

```python
await schedules.create(
    definition="benny-triage",
    input="Read and follow .agents/automations/benny/triage-issue-reports.md using .agents/benny/config.yaml.",
    every_ms=5 * 60 * 1000,
)
await schedules.create(
    definition="benny-repro-fix",
    input="Read and follow .agents/automations/benny/reproduce-and-fix-issues.md using .agents/benny/config.yaml.",
    every_ms=10 * 60 * 1000,
)
```
