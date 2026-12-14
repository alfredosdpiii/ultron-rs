export type HostKind = "ael" | "legacy";

export const AEL_WORKSPACE = "self";
export const AEL_HOME = `/w/${AEL_WORKSPACE}?view=review`;

/** The shell's own route loader fetches this graph, so a workspace that fails here would render its error page. */
export async function probeAelWorkspace(doFetch: typeof fetch = fetch): Promise<HostKind> {
  try {
    const res = await doFetch(`/api/w/${AEL_WORKSPACE}/graph`, { headers: { accept: "application/json" } });
    await res.body?.cancel();
    return res.ok ? "ael" : "legacy";
  } catch {
    return "legacy";
  }
}
