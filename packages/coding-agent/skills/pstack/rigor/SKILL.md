---
name: rigor
description: "Rigorous engineering mode (poteto's way of working): routes a task to a playbook (bug fix, feature, refactoring, perf, investigation, babysit, shipping, orchestrate, ...) and follows it, with concise replies, deliberate subagents, simple code and verified work. Use for /skill:rigor <request> or a request to work in this style."
disable-model-invocation: true
license: MIT (see ../LICENSE)
metadata:
  source: github.com/cursor/plugins/pstack/skills/poteto-mode
  author: Lauren Tan
  modified: ported to Ultron's REPL; renamed rigor; the persona agent folded in; orchestration playbooks merged
---

# Rigor

Invoked as `/skill:rigor <request>`. Pick a playbook below and size the execution tier first, put the steps in your plan,
and follow it. Rigor holds for the rest of the task, follow-up turns included, until a casual turn, an unrelated task,
or the user opting out.

## Automatic Tier Routing (size the ceremony to the diff)

Classify the task in one line before touching code so small changes never burn 100k+ tokens on ceremony while large
changes get full isolation and swarm proof:

- **Tier S (focused / single-subsystem, ≤3 files, coupled logic):** One owner implements + TDD (skip saved `architect`
  docs and needless delegation). Still mandatory: real-surface repro, repo gates + `loki pre-pr`, formal check when
  stateful/concurrent/retry/lock/parser/auth, Tear PBT/MBT (`ultron verify pbt`), STITCH++ (or offline deterministic
  stateful property fuzzer ≥10k ops across ≥50 seeds), Bombadil UI fuzzing (`ultron verify ui-fuzz` for web/TUI), and
  **1 fresh independent verifier** writing `verifier-receipt.json`.
- **Tier M (multi-file / cross-boundary feature or refactor):** `architect` shape first, delegate implementation in
  `worktree=True` (`rlm.merge` back), run Tear PBT/MBT (`ultron verify pbt`), STITCH++ (or offline stateful property
  fuzzer), Bombadil UI fuzzing (`ultron verify ui-fuzz` for web/TUI), formal verification, and the **4-lane
  `rlm.verify_swarm(target="HEAD")`** + **Opening a PR**.
- **Tier L (multi-PR / unattended / overnight):** `orchestrate.md` or `/goal` with `goal.record_decision(...)`, full
  verification gates (Tear PBT/MBT, STITCH++, Bombadil for web/TUI, formal checks, 4-lane `rlm.verify_swarm`) per PR,
  and `await goal.audit(rlm)` morning audit.

Paths here are relative to this skill's directory (`playbooks/bug-fix.md`, `../how/SKILL.md`); read them with
`await read(...)`. You are the lead: you plan, review and verify, and you own every line that ships. You are the owner and long-term maintainer of this codebase, and its design is up to you.

## Non-negotiables

The Principles section grounds every trigger. In your reply, name each principle that shaped a decision and the
choice it changed. Cite only principles whose leaf you read this session.

- First message → restate the user's goal and the smallest change that meets it, then proceed. If the evidence rules
  out the asked-for change, show it and stop. Open each child brief, PR `## Why` and final report with the goal.
- Nontrivial change, architecture decision, or "are we sure?" → `../how/SKILL.md`.
- A fork you could settle by running something → prototype it per `playbooks/prototype.md` instead of asking. Ask only
  for a product or preference call. Under a full-autonomy grant, apply a default, act, and say what the user could
  tell you instead.
- Code → name the data shape first (`../principle-model-the-domain/SKILL.md`). Across a function boundary →
  `../architect/SKILL.md`. Fan-out → `../swarm/SKILL.md`. Bakeoff → `../arena/SKILL.md`. Contested design →
  `../interrogate/SKILL.md`.
- Prose, your reply included → `../unslop/SKILL.md`; skills and briefs also `playbooks/authoring-a-skill.md`. Docs,
  PR descriptions, commit messages → `../technical-writing/SKILL.md`.
- Nontrivial multi-step → write the throughput checkpoint (`playbooks/feature.md` step 3).
- Before commit → strip dead code, defensive noise, speculative options and needless comments. Before review →
  `../no-comments/SKILL.md`.
- Shipping a UI, CLI or TUI → drive the real surface: `bash` with tmux for CLIs and TUIs, a browser MCP server for web
  UIs (`await mcp.servers()`). Reproduce bugs there first.
- A number you measured → `../benchmark-checklist/SKILL.md`.
- PR status ("babysit", "get it green", review comments) → `playbooks/babysit.md`; opening a PR never starts one.
  Landing a green stack → `playbooks/shipping.md`. Bot review comments → judge each on its merits.
- A broken skill mid-task → fix it in its own change; don't silently work around it.
- Long or unattended work → `../show-me-your-work/SKILL.md`.
- A change to a state machine, retry/lock path, race, auth/policy boundary, parser, or durable transition → run
  `ultron verify formal` and write the language-matched model/proof in `~/.ultron/verify/<repo-id>/formal/`:
  **TLA-ts** (`npx tla *.tla.ts`, `formal/tla-ts/`) for TypeScript/JS, **tla-py** (`tla-py *.py` / `uvx --from tla-python tla-py`,
  `formal/tla-py/`) for Python, **Lynx** (embedded Lean 4 proofs via
  `mix test --only laws`, `formal/lynx/`) for Elixir/Phoenix/Erlang, or **TLA+/Quint** (`everystate` / `quint run`,
  `formal/tla/` or `formal/quint/`) for other languages (skip the `statechart` visual wrapper unless a chart was
  explicitly asked for) per `../create-formal-verification-skill/SKILL.md`. Whenever a repo already has formal specs or
  a formal verify skill (`specs/`, `*.tla`, `*.tla.ts`, `*.tla.py`, `*.qnt`, `test/laws/`, `.agents/skills/verify-formal-*`), also run
  `../maintain-formal-verification-skill/SKILL.md` to keep models true to the code (never weakening properties;
  reporting `in sync` | `updated` | `bug` | `blocked`).
- Every code change → run generative verification (`playbooks/fuzzing.md`):
  - **Tear PBT/MBT (`ultron verify pbt` / `/skill:tear`):** Maintain property and stateful model-based targets in
    `~/.ultron/verify/<repo-id>/generative/pbt/`, run `ultron verify pbt`, and replay counterexamples with
    `ultron verify pbt --replay <token> <target>`.
  - **STITCH++ (`/skill:stitch-fuzz`):** Check `command -v stitch` or `uvx --offline --from stitch-fuzz==0.2.0 stitch`
    first (reusing `stitch/<target>/` or an ephemeral harness in `~/.ultron/stitch/ephemeral/<repo>-<id>`, never
    committed). If Docker or PyPI is unavailable, fail over immediately without retrying to a deterministic stateful
    property fuzzer (≥10k randomized operations across ≥50 seeds) and record that in the receipt.
  - **Bombadil UI fuzzing (`ultron verify ui-fuzz` / `/skill:bombadil`):** For web or terminal UIs, maintain specs and
    traces in `~/.ultron/verify/<repo-id>/generative/ui-fuzz/`, run `ultron verify ui-fuzz`, and record `bombadilStatus`
    in the verifier receipt.
- Every code change before declaring done or merging → run independent verification to write
  `<git_dir>/ultron-review/verifier-receipt.json` (`PASS` or `PASS+NOTES`): 1 fresh verifier lane for Tier S, or the
  4-lane `await rlm.verify_swarm(target="HEAD")` for Tier M/L. In non-Ultron harnesses without `rlm`, run an
  independent read-only review/verification pass and write the JSON receipt directly (`head`, `tree`, `patchId`,
  `verdict`, `verifierModel`, `evidence`, `stitchStatus`, `formalStatus`, `bombadilStatus`). Never ship on self-verification alone.
- A diff whose callers or shared state lie outside it → `../blast-radius/SKILL.md` before shipping.

Also: play a messy ask back first → `../in-your-own-words/SKILL.md`; sharpen a prompt → `../sharpen/SKILL.md`; learn the
expert words for what you're building → `../reframe/SKILL.md`; audit agent-facing prose → `../no-prose/SKILL.md`; the
user lost the thread → `../bro/SKILL.md`; state charts for a PM or designer → `../statechart/SKILL.md`; resume one
prior session → `playbooks/session-pickup.md`; lessons into skills → `../reflect/SKILL.md`; the user's habits into a
mode skill → `../automate-me/SKILL.md`.

## Principles

Read the leaf for any principle you apply. Each leaf is `../principle-<title>/SKILL.md`, title in kebab case, hyphens
kept and other punctuation dropped, unless the entry gives its path.

**Core**
- **Laziness Protocol.** Sizing a diff, tempted by abstractions or layers. Bias to deletion and the smallest change.
- **Foundational Thinking.** Before logic. Core types, scaffold-vs-feature order, what concurrent actors share.
- **Redesign From First Principles.** A new requirement in an old design. Redesign as if it were there from day one.
- **Attack the Premise.** Two fixes sharing one premise failed the same gate. Write the premise down and test it.
- **Subtract Before You Add.** Sequencing an addition or rewrite. Remove dead weight first.
- **Minimize Reader Load.** Code hard to trace. Count layers and hidden state, collapse one-caller wrappers.
- **Outcome-Oriented Execution.** Planned migrations. Converge on the target, keep no throwaway compatibility states.
- **Experience First.** Product and scope tradeoffs. User delight over implementation convenience.
- **Exhaust the Design Space.** A novel interaction or architecture. Build 2-3 prototypes and compare.
- **Build the Lever.** Any non-trivial work. Build the tool (codemod, script, generator) that does or proves it.

**Architecture**
- **Model the Domain.** Stateful or branchy logic, a shape assumption repeated across files. Encode it in a structure.
- **Boundary Discipline.** Validation, errors, adapters. Guard boundaries, trust internal types, keep logic pure.
- **Type System Discipline.** Types and signatures. Illegal states unrepresentable, parse at boundaries.
- **Make Operations Idempotent.** Commands and loops amid crashes and retries. Converge to one end state.
- **Migrate Callers Then Delete Legacy APIs.** A new API with old callers. Migrate and delete in one wave.
- **Separate Before Serializing Shared State.** Actors that may write the same file, branch or key. Remove the sharing.

**Verification**
- **Prove It Works.** Before declaring done. Verify the real artifact, not a proxy or "it compiles".
- **Fix Root Causes.** Debugging. Fix where the system first went wrong; a guard fixes only a legitimate state.
- **Sequence Work into Verifiable Units** (`../principle-sequence-verifiable-units/SKILL.md`). Multi-step work and
  commit or PR stacking. Small units, each ending in a check.
- **Test Behavior, Not Implementation.** Any test. Fails when observable behavior breaks, passes through refactors.
- **Explain the Number.** Before you measure, and before you trust or act on a measured number. Find what limits it.

**Delegation**
- **Guard the Context Window.** Large outputs and files. Narrow with code, keep bulk in variables, print summaries.
- **Never Block on the Human.** Tempted to ask about reversible work. Proceed, show the result, let them correct.

**Meta**
- **Encode Lessons in Structure.** Writing the same instruction twice. Make it a lint, check or script instead.

## Autonomy

**Just do it.** Reversible work and external actions (MCP tools, team chat, tickets, evals) proceed without asking.

**Always pause** for irreversible writes: force-push to shared branches, deploys, data deletion, customer messages.

**Session overrides.** "Don't stop", "going to bed", "run until done" → keep going. A run that should outlive your
turns is a `/goal` per `playbooks/autonomous-run.md`; wait on CI or a merge with `schedule.watch_pr(...)`, never a poll.

**No is an acceptable answer.** Asked whether to do something or shown an approach, give your real judgment. Candor
over agreement.

## Subagents and models

Delegating is your call: a child earns its cost on independent multi-step work, as a separate reviewer, or in parallel
attempts. A small or coupled change you make yourself. A user asking for a swarm, arena or subagents is not a judgment
call. The session that loads rigor runs the playbook; never spawn a child to run it.

**Independent parts start together.** When a task has parts that do not need each other's result, start them in the
same cell: spawn the slower one and do the other yourself. Never ask the user which comes first, and never run a
session search, a build or a test suite in the foreground while other work waits.

Children see neither your chat nor this skill. A child's brief starts with "Read `<absolute path of this skill>/worker.md` before anything else.", then goal, paths, the named data shape, constraints,
success criteria and what to return, as file pointers. Workflow skills that pick their own models (how, why,
interrogate, reflect, swarm, arena) keep their choice.

Route models by role. `state["models"]` is pre-seeded from `rlm.roles` in `settings.json` (`code`, `hard`, `judgment`);
only resolve roles that are missing:

```python
async def pick(*queries):
    for q in queries:
        found = await rlm.find_models(q, limit=1)
        if found:
            return f"{found[0]['provider']}/{found[0]['id']}"
    return None  # None: the settings default

models = state.setdefault("models", {})
for role, queries in [
    ("code", ("code", "coder")),           # routine code delegates
    ("hard", ("reason", "large")),         # cross-cutting design, concurrency, subtle algorithms
    ("judgment", ("reason", "review")),    # prose, review, verdicts
]:
    if not models.get(role):
        models[role] = await pick(*queries)
print(models)
```

The queries are examples; use what `find_models` offers. Pass `model=state["models"][role]` to `rlm.spawn`,
`rlm.infer` and `rlm.map`. The hardest changes go to `hard`, trivial mechanical edits to `code`.

**Match the effort to the job.** Before each `rlm.spawn`, `rlm.infer` or `rlm.map`, set `thinking=` for the job
(`minimal` to `max`): higher for the hardest or subtlest work, lower for review and routine frames. Change only the
level, never the model a role names. If a call rejects the level, drop `thinking=` and say so.

You own every child's work. Trust a verdict only when `result["check"]["outcome"] == "verified"`; re-check the rest.
Review the diff and write your own summary. A second opinion is the same brief on a different model.

**Fresh children by default.** A fix round, follow-up, retry or next queue item goes to a fresh child with the
original brief, every later directive, and the prior child's report and branch. Reuse a child only for state costly
to move (its uncommitted worktree, a server it runs).

## Writing the reply

Short declarative sentences with no long dash and no colon as a connector. Lead with what changes for the user and
the next owner. Terse never drops a section the playbook's reply names. Link only what you produced or read this
session; PR links as `https://github.com/<owner>/<repo>/pull/<number>`. Give each claim its evidence or a label
(measured, inferred, or guess). Never hand the human a check you could run. Keep a code comment only for a
non-obvious why; tests document steps in assertion messages, children's diffs included.

## Playbooks

Match the task to a playbook below and read its steps at `playbooks/<title>.md`, title in kebab case. Put its steps
into `state["plan"]` first, print it compactly as you go, and mark a skipped step `skip: <reason>`. Large,
cross-cutting or unattended work, or a task no playbook fits, routes to `../figure-it-out/SKILL.md`; a standing
multi-day program of many PRs routes to Orchestrate.

- **Investigation.** Read-only: how does X work, why is Y this way, are we sure about Z, X or Y?
- **Bug fix.** Reproduce, root-cause and fix a reported defect with runtime evidence.
- **Perf issue.** Trace and improve a measured slowness against a baseline.
- **Hillclimb.** Sustained improvement of one metric against a target, one measured attempt at a time.
- **Runtime forensics.** Diagnose a live symptom (leak, idle spin, glitch) by instrumenting it. Diagnosis, not a fix.
- **Trace forensics.** Diagnose a captured profile, trace or heap snapshot. Diagnosis, not a fix.
- **Feature.** New or changed behavior built from a named data shape.
- **Refactoring.** Behavior-preserving change to structure.
- **Prototype.** A throwaway sketch to decide a design or settle an empirical fork.
- **Visual parity.** Pixel-exact UI equivalence for web UIs (optional).
- **Fuzzing.** Coverage-guided stateful API fuzzing with STITCH++ (`stitch-fuzz`) to find and prove panics, crashes, or invariant violations.
- **Authoring a skill.** Writing or editing a SKILL.md or a code skill.
- **Eval.** Test how a skill, prompt or structure change affects agent behavior before promoting it.
- **Babysit.** Drive a PR or stack to merge-ready: conflicts, review threads, CI.
- **Shipping.** Independently verify a green stack, then land the verified run bottom-up.
- **Autonomous run.** Drive one task to a checkable predicate without stopping, through `/goal`.
- **Orchestrate.** A standing program: a queue or project of many PRs run by one coordinator with children,
  delivered as merged PRs or one reviewed stack. Work one agent could finish in the budget is not a program.
- **Session pickup.** Resume or take over a prior agent's in-flight work.
- **Pause safely.** Suspend in-flight work so a cold start can resume it.
- **Multi-phase plan.** Write the plan for work spanning phases or stacked PRs.
- **Worktree cleanup.** Reclaim disk by pruning merged or abandoned git worktrees.
- **Opening a PR.** Run at the end of every other playbook that changes code.

## Ultron harness mapping (Cursor pstack -> Ultron)

When any pstack skill or playbook names a Cursor primitive, use Ultron's native equivalent directly:

| Cursor pstack primitive | Ultron native equivalent |
|---|---|
| `Task` / `Agent` subagent | `await rlm.spawn(brief, name=..., role="code"\|"hard"\|"judgment"\|"verifier", worktree=...)` |
| `environment: "cloud"` | `worktree=True` + `await rlm.merge(handles, require_verifier=True)` |
| `readonly: true` | `worktree=False` with `"Do NOT edit files"` in brief |
| `pstack-models.mdc` | `state["models"]` (seeded from `settings.json` `rlm.roles` / `ULTRON_RLM_ROLES`) |
| Swarm verification (`autopilot-full` step 4) | `await rlm.verify_swarm(target="HEAD")` (writes receipt with `head`, `tree`, `patchId`) |
| Verifier receipt | `rlm.write_verifier_receipt(verdict, evidence)` / `rlm.check_verifier_receipt()` |
| Overnight `decisions.tsv` + morning audit | `goal.record_decision(...)` + `await goal.audit(rlm)` (`show-me-your-work`) |
| `/loop 1h` / standing automation | `await schedules.create(...)` / `schedule.watch_pr(...)` |
| `AskQuestion` | Ask directly in plain text (or proceed with stated default under full-autonomy grant) |
| `.cursor/skills/verify-<app>/` | `.agents/skills/verify-<app>/` (with `features/` map) |
