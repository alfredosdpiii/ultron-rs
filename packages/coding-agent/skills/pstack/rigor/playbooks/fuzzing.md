### Fuzzing

**You are the owner and long-term maintainer of this codebase, and its design is up to you.** Use STITCH++ (`stitch-fuzz`, see `/skill:stitch-fuzz`) to test real compiled code across adversarial stateful API call sequences — complementing TLA+ (which checks abstract models) and unit tests (which check hand-written inputs).

1. Check if the touched crate/library already has a `stitch/<target>/` harness (for example `stitch/tui` or `stitch/context-control`). If not, initialize a minimal ephemeral harness outside the target repo in `~/.ultron/stitch/ephemeral/<repo>-<id>` (`stitch init ~/.ultron/stitch/ephemeral/<repo>-<id> --lang <lang> --path <repo>`) so throwaway harness files never land in the PR (or in `stitch/<target>/` when permanently adding fuzzing to the repo), and ensure the repo has a `.dockerignore` excluding `target/`, `.git/`, and `node_modules/`.
2. Write or extend typed stubs (`endpoint! { ... }`) for the target APIs and add `check(cond, "...")` invariant assertions. Read the library's tests before its docs; never add guards the library itself does not require.
3. Build and validate cleanly. Check `command -v stitch` or `uvx --offline --from stitch-fuzz==0.2.0 stitch` first so offline/sandboxed environments fail fast instead of retrying PyPI (use `BUILDX_BUILDER=default` if Docker's active buildx builder uses the `docker-container` driver):
   ```sh
   BUILDX_BUILDER=default uvx --from stitch-fuzz==0.2.0 stitch build
   BUILDX_BUILDER=default uvx --from stitch-fuzz==0.2.0 stitch check
   ```
   If Docker or PyPI is unavailable, immediately run a deterministic stateful property fuzzer (≥10k randomized state-machine operations across ≥50 seeds against the real module) and record `stitchStatus: "offline-stateful-fuzz"` in the verifier receipt.
4. Run a short probe first (`stitch probe --secs 30`) and fix any stub with high bail rate (>50%) or skipped calls.
5. For deeper hardening, launch a multi-worker campaign via `bash(..., yield_after=0)` (`stitch fuzz --jobs 4`), inspect with `stitch status` and `stitch crashes`, and stop cleanly when done (`stitch stop <name>`).
6. For every reproducible crash, inspect `stitch exec <id> --trace`, classify harness bug vs real library bug, add a permanent regression test with the minimized input, fix the root cause, rebuild `stitch`, and verify `stitch exec <id>` reports `no crash`.
7. Run **Opening a PR**.

### Property & Model-Based Testing (Tear / PBT)

Pair STITCH++ with Tear property and stateful model-based testing (`/skill:tear`) for deterministic shrinking and replayable counterexample tokens.

1. Keep Tear targets and manifests outside the target repo in `~/.ultron/verify/<repo-id>/generative/pbt/`.
2. Run `ultron verify pbt` to execute all matching Rust and TypeScript property/model targets.
3. On failure, replay any counterexample token with `ultron verify pbt --replay <token> <target>`, add a permanent regression test, fix the root cause, and rerun `ultron verify pbt` until exit `0`.

### UI Fuzzing (Web & Terminal UIs with Bombadil)

For web apps and terminal UIs (TUIs), pair API fuzzing with Bombadil UI property fuzzing (`/skill:bombadil`).

1. Keep targets, TypeScript property specs, and traces outside the target repo in `~/.ultron/verify/<repo-id>/generative/ui-fuzz/` (`manifest.toml`, `specs/*.ts`, `traces/`).
2. Run `ultron verify ui-fuzz` to fuzz all matching `browser` and `terminal` targets.
3. On a property violation (exit code `2`), replay the saved trace with `ultron verify ui-fuzz --reproduce <target>` and minimize it with `ultron verify ui-fuzz --shrink <target>`.
4. Inspect browser traces with `bombadil browser inspect <trace>` or event streams with `bombadil trace <trace>`, fix the root cause, and rerun `ultron verify ui-fuzz` until exit `0`.
5. Record `bombadilStatus` (`passed` | `failed` | `skipped` | `not-applicable`) in the verifier receipt.

**Reply:** targets/endpoints fuzzed, probe/campaign stats (execs, edges, bail %), UI fuzzing status and traces, every crash or violation found and fixed, and regression tests added.
