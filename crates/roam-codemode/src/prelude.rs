//! Frozen JavaScript sandbox prelude matching upstream `packages/codemode/src/runtime/prelude-source.ts`.

/// Frozen sandbox prelude that locks down intrinsics and exposes `tools`, `ALL_TOOLS`,
/// `api(namespace)`, `searchTools`, `text`, `image`, `console`, `exit`, `store`, and `load`.
pub const PRELUDE_JS: &str = r#"(function __roamBootstrap(hostCall, toolsJson, storeJson, namespacesJson) {
  "use strict";

  const stringify = JSON.stringify;
  const parse = JSON.parse;
  const ErrorCtor = Error;
  const TypeErrorCtor = TypeError;
  const RangeErrorCtor = RangeError;
  const EXIT_SENTINEL = Object.freeze({ __roamExit: true });
  const PROP_DECL = "declarations";
  const PROP_TOOLS = "tools";
  const PROP_NS = "namespace";

  const toolList = parse(toolsJson);
  const namespaceMap = parse(namespacesJson);
  const storeData = Object.create(null);
  const initialStore = parse(storeJson);
  for (const k of Object.keys(initialStore)) {
    storeData[k] = stringify(initialStore[k]);
  }
  const storeWritesSet = Object.create(null);
  const storeWritesDelete = new Set();

  function comparableName(name) {
    return String(name).toLowerCase().replace(/[^a-z0-9]/g, "");
  }

  function invokeHost(op, payload) {
    const raw = hostCall(stringify({ op, payload }));
    const res = parse(raw);
    if (!res.ok) {
      const err = new ErrorCtor(res.error || "host call failed");
      if (res.kind) err.code = res.kind;
      throw err;
    }
    return res;
  }

  function callTool(toolName, hasArg, argValue) {
    const payload = (!hasArg || argValue === undefined)
      ? { name: toolName, omitted: true }
      : { name: toolName, omitted: false, argument: argValue };
    const res = invokeHost("tool_call", payload);
    if (res.outputHandle && res.value && typeof res.value === "object") {
      Object.defineProperty(res.value, "__outputHandle", { value: Object.freeze(res.outputHandle), enumerable: false });
    }
    return Promise.resolve(res.value);
  }

  function resolveTool(name, subset) {
    const list = subset || toolList;
    for (let i = 0; i < list.length; i++) {
      if (list[i].name === name || list[i].identifier === name) return list[i];
    }
    const wanted = comparableName(name);
    let found = null;
    for (let i = 0; i < list.length; i++) {
      const item = list[i];
      const local = item.name.includes("__") ? item.name.split("__").pop() : item.name;
      if (comparableName(item.name) === wanted || comparableName(local) === wanted) {
        if (found !== null) return null;
        found = item;
      }
    }
    return found;
  }

  function makeToolCaller(toolName) {
    return function () {
      const hasArg = arguments.length > 0 && arguments[0] !== undefined;
      return callTool(toolName, hasArg, hasArg ? arguments[0] : undefined);
    };
  }

  function resolveProxyMember(prefix, subset, prop) {
    const direct = resolveTool(prop, subset);
    if (direct) return makeToolCaller(direct.name);
    const joined = prefix ? prefix + "__" + prop : prop;
    const byPrefix = resolveTool(joined, toolList);
    if (byPrefix) return makeToolCaller(byPrefix.name);
    const matching = toolList.filter(function (t) { return t.name.startsWith(joined + "__"); });
    return matching.length > 0 ? makeNamespaceProxy(joined, matching) : makeToolCaller(joined);
  }

  function makeNamespaceProxy(prefix, subset) {
    return new Proxy(Object.create(null), {
      get(_target, prop) {
        if (typeof prop !== "string" || prop === "then") return undefined;
        if (prop === "describe") {
          return function () {
            return Promise.resolve(invokeHost("describe_namespace", { namespace: prefix }).value);
          };
        }
        if (prop === "search") {
          return function (query, limit) {
            return Promise.resolve(invokeHost("search_catalog", {
              query: String(query || ""),
              namespace: prefix,
              limit: typeof limit === "number" ? limit : 10
            }).value);
          };
        }
        return resolveProxyMember(prefix, subset, prop);
      }
    });
  }

  const tools = makeNamespaceProxy("", toolList);

  const ALL_TOOLS = Object.freeze(toolList.map(function (t) {
    return Object.freeze({
      name: t.identifier,
      rawName: t.name,
      namespace: t.namespace,
      description: t.description
    });
  }));

  function api(namespace, opts) {
    const ns = String(namespace || "");
    if (opts && typeof opts === "object" && typeof opts.query === "string") {
      return Promise.resolve(invokeHost("search_catalog", {
        query: opts.query,
        namespace: ns || null,
        limit: typeof opts.limit === "number" ? opts.limit : 10
      }).value);
    }
    const subset = toolList.filter(function (t) {
      return t.namespace === ns || comparableName(t.namespace) === comparableName(ns);
    });
    const descRes = invokeHost("describe_namespace", { namespace: ns });
    const proxy = makeNamespaceProxy(ns, subset);
    const frozenTools = Object.freeze(subset.map(function (t) {
      return Object.freeze({ name: t.name, identifier: t.identifier, description: t.description });
    }));
    return new Proxy(proxy, {
      get(target, prop) {
        if (prop === PROP_DECL) return descRes.value;
        if (prop === PROP_TOOLS) return frozenTools;
        if (prop === PROP_NS) return ns;
        return target[prop];
      }
    });
  }

  function searchTools(query, limit) {
    return Promise.resolve(invokeHost("search_catalog", {
      query: String(query || ""),
      namespace: null,
      limit: typeof limit === "number" ? limit : 10
    }).value);
  }

  function formatValue(value) {
    if (typeof value === "string") return value;
    if (value === undefined) return "undefined";
    try {
      const j = stringify(value);
      return j === undefined ? String(value) : j;
    } catch (_e) {
      return String(value);
    }
  }

  function text(value) {
    invokeHost("output_text", { text: formatValue(value), console: false });
  }

  function image(urlOrItem) {
    invokeHost("output_image", { input: urlOrItem });
  }

  function makeConsoleFn() {
    return function () {
      const parts = [];
      for (let i = 0; i < arguments.length; i++) parts.push(formatValue(arguments[i]));
      invokeHost("output_text", { text: parts.join(" "), console: true });
    };
  }

  const consoleObj = Object.freeze({
    log: makeConsoleFn(),
    info: makeConsoleFn(),
    warn: makeConsoleFn(),
    error: makeConsoleFn(),
    debug: makeConsoleFn()
  });

  function store(key, value) {
    if (typeof key !== "string" || key.length === 0) {
      throw new TypeErrorCtor("store(key, value) requires a non-empty string key");
    }
    if (value === undefined) {
      delete storeData[key];
      delete storeWritesSet[key];
      storeWritesDelete.add(key);
      return;
    }
    const serialized = stringify(value);
    if (serialized === undefined) {
      throw new TypeErrorCtor("store(key, value) requires a JSON-serializable value");
    }
    if (serialized.length > 262144) {
      throw new RangeErrorCtor("store value exceeds 256 KiB limit");
    }
    storeData[key] = serialized;
    storeWritesSet[key] = parse(serialized);
    storeWritesDelete.delete(key);
  }

  function load(key) {
    if (typeof key !== "string") return undefined;
    const raw = storeData[key];
    return raw === undefined ? undefined : parse(raw);
  }

  function exit() {
    throw EXIT_SENTINEL;
  }

  function reportDone(ok, valueOrErr) {
    const writes = { set: storeWritesSet, delete: Array.from(storeWritesDelete) };
    if (ok) {
      invokeHost("done", { ok: true, value: valueOrErr === undefined ? null : valueOrErr, hasValue: valueOrErr !== undefined, writes });
      return;
    }
    invokeHost("done", {
      ok: false,
      name: valueOrErr && valueOrErr.name ? String(valueOrErr.name) : "Error",
      message: valueOrErr && valueOrErr.message ? String(valueOrErr.message) : String(valueOrErr),
      stack: valueOrErr && valueOrErr.stack ? String(valueOrErr.stack) : null,
      writes
    });
  }

  Object.defineProperties(globalThis, {
    tools: { value: tools, enumerable: true, writable: false, configurable: false },
    ALL_TOOLS: { value: ALL_TOOLS, enumerable: true, writable: false, configurable: false },
    api: { value: api, enumerable: true, writable: false, configurable: false },
    searchTools: { value: searchTools, enumerable: true, writable: false, configurable: false },
    text: { value: text, enumerable: true, writable: false, configurable: false },
    image: { value: image, enumerable: true, writable: false, configurable: false },
    console: { value: consoleObj, enumerable: true, writable: false, configurable: false },
    store: { value: store, enumerable: true, writable: false, configurable: false },
    load: { value: load, enumerable: true, writable: false, configurable: false },
    exit: { value: exit, enumerable: true, writable: false, configurable: false },
    __roamReportDone: { value: reportDone, enumerable: false, writable: false, configurable: false },
    __roamExitSentinel: { value: EXIT_SENTINEL, enumerable: false, writable: false, configurable: false },
    __roamNamespaces: { value: Object.freeze(namespaceMap), enumerable: false, writable: false, configurable: false }
  });

  Reflect.deleteProperty(globalThis, "__roam_host_call");

  for (const proto of [Object.prototype, Array.prototype, String.prototype, Number.prototype, Boolean.prototype, Function.prototype, Promise.prototype]) {
    Object.freeze(proto);
  }
})"#;
