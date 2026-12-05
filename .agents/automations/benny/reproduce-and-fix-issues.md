# Automation 2: Reproduce and Fix Confirmed Bugs

Direct operational instructions for Ultron `schedules` / `ultron-s`. Do not register as a slash skill.

## Preflight (Fail Closed)
1. Read `.agents/benny/config.yaml`. Confirm `slack.source_channel_id`, `repository.verify_skill`, and `repository.features_dir` exist on disk. If any are missing, stop without posting.
2. Confirm `gh` CLI and Slack MCP are available.

## Procedure
1. Scan `slack.source_channel_id` for threads carrying a trusted `[benny:bug]` or `[benny:performance]` marker that have not yet been handled.
2. **Ownership & existing-PR gate:**
   - If a human explicitly claimed the fix in-thread, stop and leave it alone.
   - If an open PR or recent commit on `default_branch` may already fix the symptom, **verify that PR/commit** using `repository.verify_skill` instead of authoring a competing change, and post the verification evidence in-thread.
3. **Reproduce twice on real surface:**
   - Spawn a read-only `role="code"` child (no Slack credentials) to follow `repository.verify_skill` (`Launch -> Doctor -> Drive -> Evidence -> Cleanup`) and reproduce the exact symptom **twice** on `default_branch`, capturing concrete evidence (commands, outputs, screenshots/logs).
   - If the bug does not reproduce on `default_branch`, post the negative repro evidence in-thread and stop.
4. **One bounded root-cause fix + independent verification:**
   - Spawn a `role="hard"` worktree child (`worktree=True`, no Slack credentials) to write a failing test first (when cheap), fix the root cause, and run targeted + blast-radius checks.
   - Run `await rlm.verify_swarm(target="HEAD", verify_skill=..., features_dir=...)` to prove before/after behavior independently and write the verifier receipt.
5. **Draft PR only:**
   - Only when `verify_swarm` returns `PASS` or `PASS+NOTES`, push the branch and open a **draft** PR (`gh pr create --draft`) with reproduction steps, root cause, and before/after evidence. Never merge or deploy.
   - Post one concise thread update with the evidence summary and draft PR URL. Never post a root message in `source_channel_id`.
