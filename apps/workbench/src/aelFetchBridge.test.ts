import assert from "node:assert/strict";
import { test } from "node:test";
import { extractAelApiPath, installAelFetchBridge, type AelInvokeFn, type FetchHost } from "./aelFetchBridge.ts";

test("extractAelApiPath matches relative and same-origin /api/workspaces and /api/w/* paths", () => {
  const origin = "http://tauri.localhost";
  assert.equal(extractAelApiPath("/api/workspaces", origin), "/api/workspaces");
  assert.equal(extractAelApiPath("/api/w/self/graph", origin), "/api/w/self/graph");
  assert.equal(
    extractAelApiPath("/api/w/self/source?file=src%2Fmain.ts&start=1&end=400", origin),
    "/api/w/self/source?file=src%2Fmain.ts&start=1&end=400",
  );
  assert.equal(
    extractAelApiPath("http://tauri.localhost/api/w/self/diff?base=HEAD~1&head=HEAD", origin),
    "/api/w/self/diff?base=HEAD~1&head=HEAD",
  );
  assert.equal(
    extractAelApiPath(new URL("http://tauri.localhost/api/w/self/check?strict=true"), origin),
    "/api/w/self/check?strict=true",
  );
  assert.equal(
    extractAelApiPath(new Request("http://tauri.localhost/api/w/self/map"), origin),
    "/api/w/self/map",
  );
});

test("extractAelApiPath works with custom tauri://localhost scheme", () => {
  const origin = "tauri://localhost";
  assert.equal(extractAelApiPath("/api/w/self/graph", origin), "/api/w/self/graph");
  assert.equal(extractAelApiPath("tauri://localhost/api/workspaces", origin), "/api/workspaces");
  assert.equal(extractAelApiPath("tauri://other/api/workspaces", origin), null);
});

test("extractAelApiPath rejects cross-origin and non-AEL paths", () => {
  const origin = "http://tauri.localhost";
  assert.equal(extractAelApiPath("https://example.com/api/w/self/graph", origin), null);
  assert.equal(extractAelApiPath("//example.com/api/workspaces", origin), null);
  assert.equal(extractAelApiPath("/api/w/", origin), null);
  assert.equal(extractAelApiPath("/api/review/sessions", origin), null);
  assert.equal(extractAelApiPath("/assets/app.js", origin), null);
  assert.equal(extractAelApiPath("http://localhost:1420/api/w/self/graph", origin), null);
});

test("installAelFetchBridge routes matching GET requests to Tauri invoke and passes others through", async () => {
  const forwarded: Array<string> = [];
  const invoked: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
  const originalFetch: typeof fetch = async (input) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    forwarded.push(url);
    return new Response("passthrough", { status: 200 });
  };
  const host: FetchHost = {
    fetch: originalFetch,
    location: { origin: "http://tauri.localhost", href: "http://tauri.localhost/w/self?view=review" },
  };
  let activeRepo: string | undefined = "/repos/sample";
  const invokeFn: AelInvokeFn = async <T = unknown>(cmd: string, args?: Record<string, unknown>) => {
    invoked.push({ cmd, args });
    return { ok: true, echoedPath: args?.path } as T;
  };

  const restore = installAelFetchBridge(invokeFn, () => activeRepo, host);

  const apiRes = await host.fetch("/api/w/self/source?file=a.ts&start=1&end=50");
  assert.equal(apiRes.status, 200);
  assert.equal(apiRes.headers.get("content-type"), "application/json");
  assert.deepEqual(await apiRes.json(), {
    ok: true,
    echoedPath: "/api/w/self/source?file=a.ts&start=1&end=50",
  });
  assert.deepEqual(invoked, [
    {
      cmd: "ael_workbench_get",
      args: { path: "/api/w/self/source?file=a.ts&start=1&end=50", repoPath: "/repos/sample" },
    },
  ]);

  activeRepo = "/repos/updated";
  const wsRes = await host.fetch(new Request("http://tauri.localhost/api/workspaces"));
  assert.equal(wsRes.status, 200);
  assert.deepEqual(invoked[1], {
    cmd: "ael_workbench_get",
    args: { path: "/api/workspaces", repoPath: "/repos/updated" },
  });

  const postRes = await host.fetch("/api/w/self/graph", { method: "POST" });
  assert.equal(await postRes.text(), "passthrough");
  const otherRes = await host.fetch("/api/review/snapshot");
  assert.equal(await otherRes.text(), "passthrough");
  const remoteRes = await host.fetch("https://example.com/api/workspaces");
  assert.equal(await remoteRes.text(), "passthrough");
  assert.deepEqual(forwarded, [
    "/api/w/self/graph",
    "/api/review/snapshot",
    "https://example.com/api/workspaces",
  ]);

  restore();
  restore();
  assert.equal(host.fetch, originalFetch);
});

test("installAelFetchBridge returns 502 JSON error response when Tauri rejects", async () => {
  const host: FetchHost = {
    fetch: async () => new Response("unused"),
    location: { origin: "http://tauri.localhost", href: "http://tauri.localhost/" },
  };
  const invokeFn: AelInvokeFn = async () => {
    throw new Error("ael daemon unavailable");
  };

  const restore = installAelFetchBridge(invokeFn, () => "/repos/missing", host);
  try {
    const res = await host.fetch("/api/w/self/graph");
    assert.equal(res.status, 502);
    assert.equal(res.headers.get("content-type"), "application/json");
    assert.deepEqual(await res.json(), {
      error: {
        code: "bridge_error",
        message: "ael daemon unavailable",
      },
    });
  } finally {
    restore();
  }
});
