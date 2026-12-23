### Opening a PR

Run at the end of every other playbook that changes code.

Work from a git worktree off trunk, and keep unrelated work out of it. Children that edit files get `worktree=True` and come back through `rlm.merge`. Rebase into small, landable commits. Strip slop from the diff, then `../no-comments/SKILL.md`, then `../unslop/SKILL.md`.

**Pre-PR validation, generative verification, formal upkeep & independent verifier.** Confirm the tracked working tree is clean (`git status --porcelain --untracked-files=no` is empty), run `loki pre-pr` (size/file budget, diff-to-test pairing, wiring/manifests, DSSE attestation), run Tear PBT/MBT (`ultron verify pbt` / `/skill:tear` in `~/.ultron/verify/<repo-id>/generative/pbt/`), run STITCH++ (`stitch/<target>/` or ephemeral harness in `~/.ultron/stitch/ephemeral/<repo>-<id>`, failing over to an offline deterministic stateful property fuzzer ≥10k ops across ≥50 seeds if Docker/PyPI is unavailable), run Bombadil UI fuzzing (`ultron verify ui-fuzz` / `/skill:bombadil` for web/TUI surfaces, recording `bombadilStatus`), run `ultron verify formal` (TLA-ts for TS, tla-py for Python, Lynx/Lean 4 for Elixir/Phoenix, TLA+/Quint otherwise) + `../maintain-formal-verification-skill/SKILL.md` (or `../create-formal-verification-skill/SKILL.md` for new stateful/retry/lock/parser/auth code), and ensure the 4-lane verifier swarm (`await rlm.verify_swarm(target="HEAD")`) wrote a `PASS`/`PASS+NOTES` receipt at `<git_dir>/ultron-review/verifier-receipt.json` matching HEAD or `patchId`.

**Self-review.** Run `r = await review_api.run(rlm, "main")` after `import review_api`, then `print(r.report)` (this includes STITCH++ fuzzing with ephemeral harness synthesis when the repo has no `stitch/<target>/`). If the diff touches a parser, input check, lock/retry path, or stateful route/API and STITCH++ did not run during self-review, always run a 30s STITCH++ probe yourself (reusing `stitch/<target>/` or spawning a minimal ephemeral harness outside the repo in `~/.ultron/stitch/ephemeral/<repo>-<id>`, never committed to the repo) before opening the PR. Fix what holds up in one fix round (if a finding suspects a panic, bounds, or UTF-8 bug in a parser/stateful API, prove or refute it with `playbooks/fuzzing.md` / STITCH++). Then stop: findings left after that are reported in the PR, not acted on, and the fix round is not reviewed again. Only that one review round runs, however many children the change used.

**Title.** `type(scope): subject`, naming a real symbol when one carries the change. No trailing period.

**Body.** A one-minute briefing under 40 lines, with these `##` headings in order, dropping empty ones: `## Why`, `## What changed`, `## Scope`, `## Tradeoffs` (only rejected alternatives a reviewer would otherwise ask about), `## Blast Radius`, `## Verification`. Write it with `../technical-writing/SKILL.md`. Evidence logs and long tables go in a linked file, not the body.

**Stacks.** Stack follow-ups by base branch. Each child branch targets its parent branch (`gh pr create --base <parent-branch>`). Keep a stack to three or four PRs.

**Readiness.** Open PRs ready for review, never as a draft (omit `--draft`; `gh pr ready <number>` if one opens as draft). Opening a PR does not start a babysit.

**Review rules (the self-review above is the one review round).** The bar in the kickoff is the whole bar: add no check, gate, sign-off or review round above it. Block only for a failing run at this head or a bug a user would hit, and report anything the base already has in one line. A self-review runs at most one review round and one fix round. Findings left after that are reported, not acted on, and a fix round is never itself re-reviewed.
