---
name: telemetry-analyst
description: "Mine Ultron's own session telemetry for repeated manual agent work and turn the costliest patterns into deterministic tools. Freezes a scope, queries telemetry.summary/patterns/actions/cost, confirms each candidate by reading the real turns, ranks by frequency times failure cost, and ships the top ones as tested code skills or CLI subcommands. Use for /skill:telemetry-analyst, tool-friction audits, or 'what should we automate'."
disable-model-invocation: true
metadata:
  source: Ultron; the workflow follows Graham Helton's atel (agent telemetry in project-local SQLite)
---

# Telemetry analyst

Every session Ultron runs is already on disk. `telemetry` projects those journals into SQLite (sessions, actions,
patterns, costs) so you can ask what agents do by hand again and again, and where it fails. Your output is a short
ranked list of findings, and for the top ones a deterministic tool that replaces the manual work.

The rule: **no recommendation from counts alone.** A count says something repeats; only the turns say why and
whether a tool would help. Every finding cites at least two spans you read.

## 1. Freeze a scope

Your own session writes telemetry too. Freeze first so your queries never count your own audit:

```python
await telemetry.sync()
scope = "audit-2026-12-15"
await telemetry.scope_freeze(scope)
```

From a shell: `ultron telemetry sync` then `ultron telemetry scope freeze audit-2026-12-15`. Pass `scope=scope`
to every query below. Reuse an existing scope (`telemetry.scope_list()`) to compare against a past audit.

## 2. Query

Keep results in variables; print only the top rows.

```python
summary = await telemetry.summary(scope=scope)
patterns = await telemetry.patterns(scope=scope, min_count=3)
errors = await telemetry.actions(scope=scope, status="error")
cost = await telemetry.cost(scope=scope)
```

- `summary`: sessions, actions, error rate, tokens and cost. Sets the denominator for everything else.
- `patterns`: repeated `normalized_command`s (UUIDs, SHAs, paths and numbers folded). Candidates for a tool.
- `errors`: failing actions with `exit_code` and `error_text`. Group them by `normalized_command` and by the first
  line of `error_text`; a pattern that fails often is worth more than one that only repeats.
- `cost`: where tokens and money go per session and model. A cheap pattern with many retries can still cost more
  than a rare expensive one.

For one action in context, `telemetry.action(id)` and `telemetry.timeline(session_id)`.

## 3. Verify against the turns

For each top candidate, read three or more instances across different sessions:

```python
for a in candidate_actions[:3]:
    print(await sessions.read(a["span"], around=3))
```

Settle, per candidate:

- Is it the same task each time, or the same command serving different goals? Different goals: drop it.
- What did the agent do around it: retry, edit and rerun, parse output by hand, chain the same three calls?
- Would a tool have removed the work, or is the friction in the model's judgment? Judgment problems go to a skill
  or prompt change, not a tool.
- Does a tool for it already exist (`skills.list()`, `ultron --help`, repo scripts)? Then the finding is that agents
  do not find it: fix discovery, not code.

## 4. Rank

Score each confirmed candidate as `count × (1 + retries + failures) × median tokens per instance`, computed in
Python from the query results, not estimated. Keep the top five. Drop anything seen in fewer than two sessions.

## 5. Build the tool

Pick the narrowest form that removes the work:

- **Python helper the agent calls from the REPL**: a tested code skill.
  `await skills.propose_code(name, source, test_source, evidence)`, with the spans you read as evidence. Agents
  then use `from code_skills import <name>`.
- **Something a shell, CI or a person also needs**: a project script, an `ultron` CLI subcommand, or a repo check
  (lint, test, pre-commit hook) that makes the failure impossible.

The tool takes the variable parts the normalizer folded as arguments and returns structured data, not text to
re-parse. Test it against the real inputs you saw in the turns. Do not build past the top three in one audit.

## 6. Report

Write `audit-<date>.md` beside the scope (or in the reply when asked for a quick look). Per finding, in order of
score:

1. What repeats: the normalized command, count, sessions, failure rate, score.
2. Evidence: two or more spans, each with one quoted line.
3. Action: the tool built (path or code skill name) and how to call it, or why none was built.

End with the scope name so a later audit can compare. Re-run the same queries on a fresh scope after the tools
ship; a pattern that did not drop means agents are not using the tool.
