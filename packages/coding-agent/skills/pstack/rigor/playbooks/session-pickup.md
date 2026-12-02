### Session pickup

**You own the resume point. Read the prior trail in the REPL, don't redo it.**

1. Locate the prior trail in one cell. Check the branch, worktree, and any `pause-safely` resume note on disk; inspect prior sessions with `await sessions.list(days=7)` and `await sessions.read(session=<id>, ...)` (or `sessions.search(...)` per `../recall/SKILL.md`), a child's `rlm.finish` record, and any existing branch spec with `import spec_api; print(spec_api.read())`. Check project memory with `await memory.prepare("<topic>", scope="project")` as a lead to verify. Keep raw transcripts in Python variables; distill long spans with `rlm.infer` or `rlm.map` frames rather than spawning a subagent just to read (`../principle-guard-the-context-window/SKILL.md`).
2. Reconstruct operational state from the real repo and trail: current branch and worktree (`git status`, `git log --oneline <base>..HEAD`, `git diff --stat <base>`), what already landed, open acceptance items in `spec_api.read()` or the resume note, and decisions already made. Treat the prior trail as authoritative input and resist the bias to re-derive it.
3. Diff done vs pending. Compare what landed against the goal and spec, write the remaining steps into `state["plan"]`, and name the resume point. Do not re-run a prior repro or redo completed work: a "verify from scratch" pass treats an authoritative trail as untrustworthy.
4. Hand off the remaining work to the matching playbook (`bug-fix.md`, `feature.md`, `babysit.md`, `shipping.md`, etc.) and pick the verdict: continue execution, ship a finished branch, ratify or override a prior conclusion, or postmortem a failed run. This playbook ends here; the routed playbook owns the rest.
5. Before declaring done, verify inherited claims against the original goal on the real artifact (`../principle-prove-it-works/SKILL.md`). A passing prior self-report is not proof.

**Reply:** where the prior run stopped (cite `session://<id>#<from>..<to>`, branch, or note path), what you inherited vs redid (ideally nothing redone), the resume point, and the outcome.
