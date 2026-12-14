export type AelInvokeFn = <T = unknown>(
  cmd: string,
  args?: Record<string, unknown>,
) => Promise<T>;

export interface FetchHost {
  fetch: typeof fetch;
  location?: Pick<Location, "origin" | "href">;
}

const DEFAULT_ORIGIN = "http://localhost";

function resolveBaseUrl(baseOrigin?: string): URL {
  if (baseOrigin && baseOrigin !== "null") {
    try {
      return new URL(baseOrigin);
    } catch {
      // Fall through to default origin for malformed overrides.
    }
  }
  if (typeof window !== "undefined") {
    const candidate =
      window.location.origin && window.location.origin !== "null"
        ? window.location.origin
        : window.location.href;
    if (candidate) {
      try {
        return new URL(candidate);
      } catch {
        // Fall through to default origin.
      }
    }
  }
  return new URL(DEFAULT_ORIGIN);
}

function readInputUrl(input: RequestInfo | URL): string | null {
  if (typeof input === "string") {
    return input;
  }
  if (input instanceof URL) {
    return input.href;
  }
  if (typeof input === "object" && input !== null && "url" in input && typeof input.url === "string") {
    return input.url;
  }
  return null;
}

function readRequestMethod(input: RequestInfo | URL, init?: RequestInit): string {
  if (init?.method) {
    return init.method.toUpperCase();
  }
  if (
    typeof input === "object" &&
    input !== null &&
    !(input instanceof URL) &&
    "method" in input &&
    typeof input.method === "string"
  ) {
    return input.method.toUpperCase();
  }
  return "GET";
}

function isAelApiPathname(pathname: string): boolean {
  return pathname === "/api/workspaces" || (pathname.startsWith("/api/w/") && pathname.length > "/api/w/".length);
}

export function extractAelApiPath(input: RequestInfo | URL, baseOrigin?: string): string | null {
  const rawUrl = readInputUrl(input);
  if (!rawUrl) {
    return null;
  }
  const base = resolveBaseUrl(baseOrigin);
  let parsed: URL;
  try {
    parsed = new URL(rawUrl, base);
  } catch {
    return null;
  }
  if (parsed.protocol !== base.protocol || parsed.host !== base.host) {
    return null;
  }
  if (!isAelApiPathname(parsed.pathname)) {
    return null;
  }
  return `${parsed.pathname}${parsed.search}`;
}

export function installAelFetchBridge(
  invokeFn: AelInvokeFn,
  getRepoPath: () => string | undefined,
  target?: FetchHost,
): () => void {
  const host: FetchHost | undefined = target ?? (typeof window !== "undefined" ? window : undefined);
  if (!host || typeof host.fetch !== "function") {
    return () => {};
  }

  const rawOriginalFetch = host.fetch;
  const boundOriginalFetch = rawOriginalFetch.bind(host);

  const bridgedFetch: typeof fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
    if (readRequestMethod(input, init) !== "GET") {
      return boundOriginalFetch(input, init);
    }
    const baseOrigin =
      host.location?.origin && host.location.origin !== "null"
        ? host.location.origin
        : host.location?.href;
    const path = extractAelApiPath(input, baseOrigin);
    if (!path) {
      return boundOriginalFetch(input, init);
    }

    try {
      const data = await invokeFn("ael_workbench_get", {
        path,
        repoPath: getRepoPath(),
      });
      return new Response(JSON.stringify(data), {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    } catch (err: unknown) {
      const message = err instanceof Error ? err.message : String(err);
      return new Response(
        JSON.stringify({
          error: {
            code: "bridge_error",
            message,
          },
        }),
        {
          status: 502,
          headers: { "content-type": "application/json" },
        },
      );
    }
  };

  host.fetch = bridgedFetch;

  let restored = false;
  return () => {
    if (restored) {
      return;
    }
    restored = true;
    if (host.fetch === bridgedFetch) {
      host.fetch = rawOriginalFetch;
    }
  };
}
