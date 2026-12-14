import assert from "node:assert/strict";
import { test } from "node:test";
import { AEL_HOME, probeAelWorkspace } from "./aelProbe.ts";

const respond = (status: number) => (async () => new Response("{}", { status })) as typeof fetch;

test("a workspace whose graph loads opens in the AEL shell", async () => {
  assert.equal(await probeAelWorkspace(respond(200)), "ael");
});

test("a repository without .ael falls back to the legacy workbench", async () => {
  assert.equal(await probeAelWorkspace(respond(404)), "legacy");
  assert.equal(await probeAelWorkspace(respond(500)), "legacy");
});

test("an unreachable backend falls back to the legacy workbench", async () => {
  const down = (async () => {
    throw new TypeError("fetch failed");
  }) as typeof fetch;
  assert.equal(await probeAelWorkspace(down), "legacy");
});

test("the desktop opens on the review perspective of the self workspace", () => {
  assert.equal(AEL_HOME, "/w/self?view=review");
});
