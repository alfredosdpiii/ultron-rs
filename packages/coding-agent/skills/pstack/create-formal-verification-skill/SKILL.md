---
name: create-formal-verification-skill
description: "Generate a project-local skill that formally verifies the code where a bug costs the most and tests reach the least, in any language, with whichever verification tool fits. Use for /skill:create-formal-verification-skill, \"model-check this race\", \"prove this invariant\", or when concurrency, retries, state machines, parsers, or unsafe code need more than tests."
disable-model-invocation: true
license: MIT (see ../LICENSE)
metadata:
  source: github.com/cursor/plugins/pstack/skills/create-formal-verification-skill
  author: Lauren Tan
  modified: ported to Ultron's REPL
---

# Create a formal verification skill

A test checks the cases that someone thought to write. Formal verification checks every case in a stated scope: every order of steps in a model, every input up to a bound, or every input. This skill finds the part of the repo where that matters most, verifies one property of it, and leaves a project-local skill that lets the next agent check a change against that property. Write that skill for an agent who reads it cold, mid-change, and has never seen your work. The user must be able to trust the result and act on it without learning the verification language.

## One change, no verify skill yet

When the task in front of you is one change to a state machine, a retry path, a race or a parser, and the project has no verify skill for it, do not stop at reading this file and do not generate a skill. Verify that change now:

1. Write a model of the changed code (TLA+ by default) and state the property the bug broke in one sentence.
2. Run the checker on the model of the old code and see it fail, then on the fix and see it pass. Read both results with the pstack statechart skill.
3. Report the command and what it printed.

An exhaustive test over every reachable state is an acceptable substitute only when you counted the states and say so in the reply: give the count and why a model would add nothing. Generate the skill below when the user asks for one, or when the same area needs verifying a second time.

## Choose the target from the code

Answer from the codebase, and ask the user only what you cannot observe. If the user named an area or a bug, start there.

A good target is a promise the code makes, where a break harms users and tests rarely reach the case that breaks it. Choose the strongest such target in the repo, not the one that is easiest to verify.

## Let the question choose the tool

Pick the tool that answers the question at the lowest cost: a model checker, a proof assistant, an SMT-backed verifier, or another tool. Route by language first when a code-level formal tool exists:
- **Python:** use **tla-py** (`tla-py [name].py` / `uvx --from tla-python tla-py`, docs: `https://theexperiencecompany.github.io/tla-py/llms.txt`; needs Java 11+ or `--engine python`) stored in `~/.ultron/verify/<repo-id>/formal/tla-py/`. Keep state in module-level variables, expose public actions and no-arg `-> bool` invariants, use `@tla.always`/`@tla.eventually`/`@tla.leads_to`/`@tla.fair` for temporal properties, and drive real async code with `tla.bind`/`tla.environment`/`tla.state`, `--crashes` and `--replay`.
- **TypeScript / JavaScript:** use **TLA-ts** (`npx tla [name].tla.ts`, docs: `https://www.tla-ts.com/llms.txt`) stored in `~/.ultron/verify/<repo-id>/formal/tla-ts/`. Keep state in top-level `let` variables in `[name].tla.ts`, import the real TS functions/classes under test, export actions and boolean invariants/checks, and use JSDoc `@always`/`@eventually`/`@fair` for temporal properties.
- **Elixir / Phoenix / Erlang:** use **Lynx** (embedded Lean 4 proofs over the real Erlang/Elixir code, `https://github.com/josevalim/lynx`, `https://dashbit.co/blog/formally-verifying-erlang-elixir-programs-with-lean`) stored in `~/.ultron/verify/<repo-id>/formal/lynx/` (an external Mix project with a `path:` dep or `Mix.install` script so the target repo stays clean) or `test/laws/*_test.exs`, run with `mix test --only laws`. Use `laws` (`requires:`/`ensures:` + `~LEAN` proofs) for totality, roundtrips, equivalence, idempotence, and algebraic laws, and `server_law` / `unbounded_server_law` (`reaches:`/`ensures:`/`:always`) for GenServers and concurrent OTP/Phoenix processes.
- **Other languages (or protocol-level models):** write TLA+ in `~/.ultron/verify/<repo-id>/formal/tla/` checked with everystate (`npx everystate Spec.tla`: one native binary with TLC's CLI and no Java) or Quint in `~/.ultron/verify/<repo-id>/formal/quint/` checked with `quint run`. Whether the code itself behaves for every input, as with memory safety, overflow, or a data-structure invariant, usually suits a verifier that runs on the code. If no verifier runs on this language, say so, and test the real code with generated inputs, not a hand model of the function. A property that must hold at every size, where a bound is not enough, can need a proof. For small pure logic whose rules can be stated as laws (a parser, money or date math, a merge or replay rule, a permission rule), that proof is Bend, per Ultron's bundled `../../ultron/verified-core/SKILL.md`: the laws are proved for every input, and the real code is either the compiled Bend (JS or TS) or checked against it as a differential oracle (any other language), which is evidence about the real code, not a proof of it. Prefer a tool that the repo's developers can install and run, and tell the user why you chose it.

## What makes it good

- **True to the code.** Every part of the model or proof points to code that a reviewer can open. What the verification treats as one indivisible step is one indivisible step in the code. Names come from this repo.
- **Able to fail.** A check that you have never seen fail proves nothing. Show each property failing on a broken variant of the code it guards, such as a removed check or a reordered step.
- **Findings stay findings.** When the current code breaks the property, report it with the counterexample in the code's terms. Do not weaken the property or the model until it passes, and do not change product code unless the user asks.
- **Honest about scope.** Say what is verified, under which bounds and assumptions, and what is left out. A pass covers the model or the bound, not the whole system.
- **Readable without the tool.** State the property and the harm in one plain sentence each. Tell a counterexample as a short sequence of steps in the code's words.
- **Cheap to rerun.** One command, a reproducible tool version, and a run short enough that the next agent will use it on every relevant change.
- **Kept in step with the code.** Record which files and functions each check covers, and the commit at which you last confirmed that the verification describes them. When the covered code changes after that commit, the next agent can see that the verification needs another look.

## Generate the verify skill

Write a project-local skill, `.pi/skills/verify-<area>/SKILL.md`, with frontmatter that names the area and says when to use it. Without frontmatter, the skill never registers. From the skill alone, the next agent must be able to tell whether a change touches the verified code, run the check, tell a real bug from a modeling error, and update the verification when a change is intended. Put the coverage record and the sync commit in the skill, and tell the next agent to move the sync commit forward only after it confirms that the verification describes the code at the new commit. Use this repo's real commands, paths, and nouns, and leave no placeholders. Write each command as REPL code the reader can paste (`await bash('''...''')`), and pin the tool version in the command or a script in the skill's `scripts/`. For a TLA+ model, record the pinned everystate version and the command (`npx everystate@<version> -config <config>.cfg Spec.tla`); it needs no Java. Give each broken variant its own config that sets the model's constants, so the check shows it failing on every run.

If the check is a TLA+ model, tell the next agent to read every result with the pstack statechart skill (`/skill:statechart`, bundled with Ultron). It shows each invariant violation the checker finds as its shortest path in plain words. When the check passes, statechart draws a chart of how the system moves between states. Refer to it by name. Its commands, options, and the path of the bundled skills change between releases and machines, so copy none of them into the generated skill or its scripts.

## Prove it before you hand off

Follow the generated skill once, as the next agent would, on a scratch change that breaks the property in the real code. It must catch the break. Then drop the scratch change and confirm that the check is back where it started: passing, or failing only on the findings you will report. A verify skill that was never run is a draft. If the skill misses the break or a step does not run, fix the skill or the verification, not the scratch change.

## Hand off

Tell the user what you verified, which tool you used and why, the bounds, what the check found in plain words, how to run it, and what it does not cover. Suggest a second target only if you found a close one. Point the user at `/skill:maintain-formal-verification-skill` (`../maintain-formal-verification-skill/SKILL.md`) for bringing the verification back in line after changes that did not recheck it.
