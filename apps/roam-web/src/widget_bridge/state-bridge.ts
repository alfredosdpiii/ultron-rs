import { BRIDGE_CHANNEL, STATE_GLOBAL, STATE_OPS_MAX, type StateDeltaOp, type WidgetState } from "./types.ts";

export function applyStateDeltaOps(
	base: Readonly<Record<string, unknown>>,
	ops: readonly StateDeltaOp[],
): Record<string, unknown> {
	const next: Record<string, unknown> = { ...base };
	for (const op of ops) {
		if (op.op === "set") {
			next[op.key] = op.value;
		} else if (op.op === "delete") {
			delete next[op.key];
		} else if (op.op === "merge") {
			for (const [k, v] of Object.entries(op.values)) {
				next[k] = v;
			}
		} else if (op.op === "increment") {
			const cur = typeof next[op.key] === "number" ? (next[op.key] as number) : 0;
			next[op.key] = cur + op.delta;
		}
	}
	return next;
}

export const STATE_MODULE_CODE = `(() => {
globalThis["${STATE_GLOBAL}"] = function createStateBridge(host) {
  let current = undefined;
  let revision = 0;
  let hydrated = false;
  const watchers = new Set();
  const waiters = [];
  const pendingChanges = new Map();

  const notify = () => {
    const snap = current ? Object.freeze({ ...current }) : Object.freeze({});
    for (const fn of [...watchers]) {
      try { fn(snap, revision); } catch (err) { host.post({ kind: "error", source: "uncaught", text: String((err && err.stack) || err) }); }
    }
    while (waiters.length > 0) {
      const w = waiters.shift();
      w.resolve(snap);
    }
  };

  host.onMessage((msg) => {
    if (msg.kind === "state" && msg.value && typeof msg.value === "object") {
      current = { ...msg.value };
      revision = typeof msg.revision === "number" ? msg.revision : revision;
      hydrated = true;
      notify();
      return;
    }
    if (msg.kind === "changed" && pendingChanges.has(msg.id)) {
      const p = pendingChanges.get(msg.id);
      pendingChanges.delete(msg.id);
      if (msg.ok) {
        if (typeof msg.revision === "number") revision = msg.revision;
        p.resolve(revision);
      } else {
        p.reject(new Error(String(msg.error || "state change refused")));
      }
    }
  });

  const buildOpsFromDraft = (before, draft) => {
    const ops = [];
    for (const key of Object.keys(before)) {
      if (!(key in draft)) ops.push({ op: "delete", key });
    }
    for (const [key, value] of Object.entries(draft)) {
      if (JSON.stringify(before[key]) !== JSON.stringify(value)) {
        ops.push({ op: "set", key, value });
      }
    }
    return ops;
  };

  return Object.freeze({
    get value() { return current ? Object.freeze({ ...current }) : undefined; },
    get revision() { return revision; },
    get() {
      if (hydrated) return Promise.resolve(Object.freeze({ ...current }));
      return new Promise((resolve, reject) => waiters.push({ resolve, reject }));
    },
    watch(fn) {
      watchers.add(fn);
      if (hydrated) {
        try { fn(Object.freeze({ ...current }), revision); } catch (err) { host.post({ kind: "error", source: "uncaught", text: String((err && err.stack) || err) }); }
      }
      return () => watchers.delete(fn);
    },
    change(mutatorOrOps) {
      const runChange = () => new Promise((resolve, reject) => {
        let ops;
        if (Array.isArray(mutatorOrOps)) {
          ops = mutatorOrOps;
        } else if (mutatorOrOps instanceof Function) {
          const before = current ? { ...current } : {};
          const draft = { ...before };
          try { mutatorOrOps(draft); } catch (err) { reject(err); return; }
          ops = buildOpsFromDraft(before, draft);
        } else {
          reject(new Error("pi.state.change expects a function or op array"));
          return;
        }
        if (ops.length === 0) { resolve(revision); return; }
        if (ops.length > ${STATE_OPS_MAX}) { reject(new Error("too many state ops")); return; }
        const id = host.nextId();
        pendingChanges.set(id, { resolve, reject });
        host.post({ kind: "change", id, ops });
      });
      if (hydrated) return runChange();
      return this.get().then(() => runChange());
    },
  });
};
})();`;

export function makeStateMessage(state: WidgetState) {
	return {
		channel: BRIDGE_CHANNEL,
		kind: "state" as const,
		value: state.value,
		revision: state.revision,
	};
}
