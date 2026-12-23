---
name: verify-store
description: Populate and run Ultron's external per-repo verification store (~/.ultron/verify/<repo-id>/) for formal specs (TLA+/TLA-ts/tla-py/Quint/Lynx+Lean/Z3/Alloy/Kani/Lean), persistent PBT/model-based tests, STITCH++ fuzzing, AST codemods, dead-code ratchets, and rule evals without dirtying the target repo.
---

# External Per-Repo Verification Store

Ultron keeps heavy deterministic verification artifacts **outside** the target git repository under `~/.ultron/verify/<repo-id>/` so every PR gets full factory rigor without polluting the target repo's git tree.

Run `ultron verify init` (or `ultron verify status`) in any repository to print its exact `<store>` path, detected languages, archetypes, and Mac Mini offload pool.

## Where to put each artifact

| What you're building | Path inside `<store>` | How it runs |
|---|---|---|
| **TLA+ / `everystate` specs** | `formal/tla/*.tla` + register in `formal/manifest.toml` (`tool = "tla"`, `watch_prefixes = [...]`) | Automatically on `ultron verify formal` and `gh pr create` when watched files change |
| **TLA-ts (TypeScript / JS)** | `formal/tla-ts/*.tla.ts` (auto-discovered on TS/JS diffs, or register `tool = "tla-ts"`) | Runs `npx tla <file.tla.ts>` (`https://www.tla-ts.com/llms.txt`) with `TARGET_REPO_ROOT` set; imports real TS code under test |
| **tla-py (Python)** | `formal/tla-py/*.py` (auto-discovered on Python diffs, or register `tool = "tla-py"`) | Runs `tla-py <file.py>` / `uvx --from tla-python tla-py` (`https://theexperiencecompany.github.io/tla-py/llms.txt`) with `TARGET_REPO_ROOT` and `PYTHONPATH` set; imports real Python code under test |
| **Quint specs** | `formal/quint/*.qnt` + register in `formal/manifest.toml` (`tool = "quint"`, `invariant = "..."`) | Runs `quint run` (and ephemeral Quint runs automatically in `autoreview`) |
| **Lynx (Elixir / Phoenix + Lean 4)** | `formal/lynx/` (external Mix project with `path:` dep, `Mix.install` `.exs`, or repo `test/laws/*_test.exs`; auto-discovered on Elixir diffs or `tool = "lynx"`) | Runs `mix test --only laws` / `mix test <file>` / `elixir <file>` (`josevalim/lynx` embedded Lean 4 proofs) with `TARGET_REPO_ROOT` set |
| **Trace conformance** | `formal/manifest.toml` (`tool = "conform"`, `trace = "trace.ndjson"`) | Runs `everystate conform` against recorded runtime traces in `cache/` |
| **Z3Py SMT invariants** | `formal/smt/*.py` + register in `formal/manifest.toml` (`tool = "z3py"`) | Runs via `uvx --with z3-solver python3` with `TARGET_REPO_ROOT` set |
| **Alloy 6 / Kani / Anneal / Lean 4** | `formal/alloy/*.als`, `formal/kani/Cargo.toml`, `formal/anneal/`, `formal/lean/` | Registered in `formal/manifest.toml` (`tool = "alloy" \| "kani" \| "anneal" \| "lean"`) |
| **Property & model-based tests** | `generative/pbt/{py,ts,rs,go,ex,tear}/` | Automatically run by `ultron verify pbt` and `gh pr create` (incl. Tear PBT/MBT, `tpbt1_` replay via `ultron verify pbt --replay <token> <target>`) |
| **STITCH++ fuzzing** | `generative/fuzz/` | Managed automatically by `/review` STITCH++ stage |
| **Bombadil UI fuzzing (Web & TUI)** | `generative/ui-fuzz/{manifest.toml,specs/,traces/}` | Automatically run by `ultron verify ui-fuzz`, `ultron verify gate`, and `gh pr create` |
| **AST codemods (`ast-grep`)** | `codemods/sgconfig.yml` + `codemods/rules/*.yml` | Checked on `gh pr create`; apply with `ultron verify codemods --apply` |
| **Dead-code baselines** | `baselines/deadcode.<tool>.json` | Auto-initialized and auto-ratcheted downward by `ultron verify deadcode` |
| **Contracts & golden tests** | `contracts/manifest.toml` + OpenAPI specs | Runs `oasdiff breaking` on changed OpenAPI specs + custom contract checks |
| **Record & replay** | `replay/manifest.toml` + golden outputs | Replays recorded CLI/request transcripts and blocks stdout/exit-code drift |
| **Hermetic CI** | `.github/workflows/*.yml` | Runs workflow steps inside `bwrap --unshare-net --clearenv` (or clean-env fallback) |
| **Rule/skill evals** | `rule-evals/promptfooconfig.yaml` + `ab-tasks.toml` | Triggered on `AGENTS.md`/`SKILL.md` edits: Tier 0 lint + Tier 1 Promptfoo + Tier 2 A/B regression |

## When to add specs or harnesses
- **TypeScript / JS state machines, races, classes, async flows:** add a separate `[name].tla.ts` model under `formal/tla-ts/` importing the real TS code under test (`npx tla <file.tla.ts>`, docs: `https://www.tla-ts.com/llms.txt`).
- **Python state machines, async code, Redis/I/O fault interleavings:** add a `[name].py` model under `formal/tla-py/` importing the real Python code (`tla.bind`, `tla.environment`, `tla.state`; check crashes with `--crashes`, replay counterexamples with `--replay`; docs: `https://theexperiencecompany.github.io/tla-py/llms.txt`).
- **Elixir / Phoenix / Erlang laws, codecs, concurrent processes, GenServers:** add Lynx embedded Lean 4 proofs (`use Lynx.Case`, `laws`, `server_law`, `unbounded_server_law`) under `formal/lynx/` (external Mix harness with `path:` dep or `Mix.install` `.exs` so target `mix.exs`/`mix.lock` stay untouched, or `tool = "lynx"` pointing to `test/laws/*_test.exs`).
- **Other languages' state machines, retries, locks, leases, queues:** add a TLA+ spec under `formal/tla/` (or Quint spec under `formal/quint/`) and a `watch_prefixes` entry in `formal/manifest.toml`.
- **RBAC/ABAC, pricing, quotas, routing rules:** add a Z3Py script under `formal/smt/` that reads the target repo's live config via `os.environ["TARGET_REPO_ROOT"]`.
- **Parsers, codecs, stateful APIs:** add Tear PBT (`tear-pbt`, `@anomaly/tear/pbt`, `TearPBT`) or Hypothesis / `fast-check` / `proptest` / `rapid` harnesses under `generative/pbt/{rs,ts,py,go,ex}/` (Rust runs with `PBT_FAILURE_DIR` redirected to `<store>/cache/tear-failures`).
- **Stateful protocols, concurrent races, multi-process flows:** add Tear MBT (`*.tear.ts`, `*.system.ts`, or Rust `tear-host` crates) under `generative/pbt/tear/` (or `generative/pbt/ts/`). Replay any `tpbt1_...` counterexample with `ultron verify pbt --replay <token> <target>`.
- **Web UIs and terminal UIs (TUIs):** add a Bombadil target in `generative/ui-fuzz/manifest.toml` and TypeScript property specs under `generative/ui-fuzz/specs/`; traces persist in `generative/ui-fuzz/traces/` for `ultron verify ui-fuzz --reproduce <target>` and `--shrink <target>`.
- **Repo-wide migrations or forbidden patterns:** add an `ast-grep` rule under `codemods/rules/` with `severity: error`.
