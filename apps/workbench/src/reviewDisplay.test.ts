import assert from "node:assert/strict";
import { test } from "node:test";
import { firstLine, normalizeReviewSession, productionFirst, rankAelContracts } from "./reviewDisplay.ts";
import type { MatchedAelContract, ReviewFileSummary, ReviewSession } from "./reviewTypes.ts";

function contract(partial: Partial<MatchedAelContract> & { entity_id: string }): MatchedAelContract {
  return {
    kind: "invariant",
    title: partial.entity_id,
    statement: "",
    role: "linked",
    binding_evidence: [],
    links: [],
    verified_by: [],
    source: null,
    provenance: "declared",
    ...partial,
  } as MatchedAelContract;
}

function file(path: string, is_test = false): ReviewFileSummary {
  return { path, is_test } as ReviewFileSummary;
}

test("literal backslash-n in a subject collapses to its first line", () => {
  assert.equal(firstLine("fix(visits): drop\\n\\n- bullet"), "fix(visits): drop");
});

test("production files precede tests and config", () => {
  const ordered = productionFirst([file("package.json"), file("tests/a.test.ts", true), file("lib/a.ts")]);
  assert.deepEqual(ordered.map((f) => f.path), ["lib/a.ts", "tests/a.test.ts", "package.json"]);
});

test("session normalization cleans titles and orders files", () => {
  const session = {
    commits: [],
    stories: [{ title: "t\\n\\nbody", intent: "a\\nb", commits: [], files: [file("x.md"), file("lib/x.ts")] }],
  } as never as ReviewSession;
  const [story] = normalizeReviewSession(session).stories;
  assert.equal(story?.title, "t");
  assert.equal(story?.intent, "a\nb");
  assert.equal(story?.files[0]?.path, "lib/x.ts");
});

test("verifier on a changed file outranks unrelated broad rules", () => {
  const contracts = [
    contract({ entity_id: "unrelated", verified_by: [{ kind: "symbol", name: "n", file: "tests/other.test.ts" }] }),
    contract({ entity_id: "related", verified_by: [{ kind: "symbol", name: "n", file: "tests/visit-store.test.ts" }] }),
    contract({ entity_id: "ownership", role: "bound", binding_evidence: ["Ownership glob `a/**` matches `a/b`"] }),
  ];
  const { relevant, other } = rankAelContracts(contracts, ["lib/visit-store.ts"]);
  assert.deepEqual(relevant.map((c) => c.entity_id), ["ownership", "related"]);
  assert.deepEqual(other.map((c) => c.entity_id), ["unrelated"]);
});

test("linked contract without verifier ranks relevant when linked to a bound entity", () => {
  const contracts = [
    contract({ entity_id: "bound-entity", role: "bound", binding_evidence: ["Symbol `foo`"] }),
    contract({
      entity_id: "linked-no-verifier",
      role: "linked",
      links: [{ rel: "constrains", kind: "invariant", id: "bound-entity", outgoing: true }],
      verified_by: [],
    }),
    contract({
      entity_id: "unlinked-no-verifier",
      role: "linked",
      links: [{ rel: "constrains", kind: "invariant", id: "some-other-entity", outgoing: true }],
      verified_by: [],
    }),
  ];
  const { relevant, other } = rankAelContracts(contracts, ["lib/visit-store.ts"]);
  assert.deepEqual(relevant.map((c) => c.entity_id), ["bound-entity", "linked-no-verifier"]);
  assert.deepEqual(other.map((c) => c.entity_id), ["unlinked-no-verifier"]);
});
