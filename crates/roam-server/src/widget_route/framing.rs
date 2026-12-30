use crate::widget_route::types::{
    BRIDGE_CHANNEL, ERROR_MAX, PRESENCE_MAX, PRESENCE_MS, RUN_VALUE_MAX, SEND_MAX, STATE_GLOBAL,
};

pub const FRAME_CSP: &str = "default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' 'wasm-unsafe-eval' https:; style-src 'unsafe-inline' https:; img-src data: blob: https:; font-src data: https:; media-src data: blob: https:; connect-src https:; worker-src blob:; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; sandbox allow-scripts allow-modals";

/// Validates an HTTP(S) origin suitable for `Content-Security-Policy: frame-ancestors`.
pub fn validate_framer_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))?;
    if rest.is_empty() {
        return None;
    }
    if rest.contains('/') || rest.contains('?') || rest.contains('#') || rest.contains('@') {
        return None;
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_ascii_control() || ch.is_ascii_whitespace() || matches!(ch, ';' | ',' | '\'' | '"'))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Returns strict dual-sandbox HTTP headers for a served widget document.
/// Unframed responses emit `X-Frame-Options: SAMEORIGIN`; framed Radius responses rely on `frame-ancestors`.
pub fn frame_headers(framer: Option<&str>) -> Vec<(String, String)> {
    let mut headers = Vec::with_capacity(4);
    if let Some(origin) = framer.and_then(validate_framer_origin) {
        headers.push((
            "Content-Security-Policy".to_owned(),
            format!("{FRAME_CSP}; frame-ancestors 'self' {origin}"),
        ));
    } else {
        headers.push((
            "Content-Security-Policy".to_owned(),
            format!("{FRAME_CSP}; frame-ancestors 'self'"),
        ));
        headers.push(("X-Frame-Options".to_owned(), "SAMEORIGIN".to_owned()));
    }
    headers.push(("Cache-Control".to_owned(), "no-store".to_owned()));
    headers.push(("X-Content-Type-Options".to_owned(), "nosniff".to_owned()));
    headers
}

/// Redacts a widget's one-time load URL or token from an error string and enforces `ERROR_MAX`.
pub fn redact_error_text(text: &str, secret_url_or_token: Option<&str>) -> String {
    let mut cleaned = text.to_owned();
    if let Some(secret) = secret_url_or_token
        && !secret.is_empty()
    {
        cleaned = cleaned.replace(secret, "widget");
    }
    cleaned = redact_frame_urls(&cleaned);
    truncate_chars(&cleaned, ERROR_MAX)
}

fn redact_frame_urls(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = find_widget_frame_url(rest) {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let end = tail
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | ')' | '>' | ']' | '}'))
            .unwrap_or(tail.len());
        out.push_str("widget");
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn find_widget_frame_url(haystack: &str) -> Option<usize> {
    let prefixes = ["http://", "https://", "/_pi-roam/widgets/frame/", "/_p4/widgets/frame/"];
    let mut best: Option<usize> = None;
    for prefix in prefixes {
        let mut search_from = 0;
        while let Some(rel) = haystack[search_from..].find(prefix) {
            let idx = search_from + rel;
            let tail = &haystack[idx..];
            let end = tail
                .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | ')' | '>' | ']' | '}'))
                .unwrap_or(tail.len());
            let candidate = &tail[..end];
            if candidate.contains("/widgets/frame/") {
                best = Some(best.map_or(idx, |prev| prev.min(idx)));
                break;
            }
            search_from = idx + prefix.len();
        }
    }
    best
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    text.chars().take(max_chars).collect()
}

/// Injects the inline bridge script right after any leading doctype so the document stays in standards mode
/// while keeping the stored widget HTML immutable.
pub fn framed_page(html: &str) -> String {
    let script = format!("<script>{}</script>", bridge_script());
    let insert_at = find_doctype_end(html).unwrap_or(0);
    let mut out = String::with_capacity(html.len() + script.len());
    out.push_str(&html[..insert_at]);
    out.push_str(&script);
    out.push_str(&html[insert_at..]);
    out
}

fn find_doctype_end(html: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut i = 0;
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if html[i..].starts_with("<!--") {
            let end = html[i + 4..].find("-->")?;
            i = i + 4 + end + 3;
            continue;
        }
        break;
    }
    let tail = &html[i..];
    if tail.len() < 14 {
        return None;
    }
    let prefix = &tail[..9];
    if !prefix.eq_ignore_ascii_case("<!doctype") {
        return None;
    }
    let after_dt = &tail[9..];
    let ws_len = after_dt.bytes().take_while(u8::is_ascii_whitespace).count();
    if ws_len == 0 {
        return None;
    }
    let after_ws = &after_dt[ws_len..];
    if after_ws.len() < 4 || !after_ws[..4].eq_ignore_ascii_case("html") {
        return None;
    }
    let close = tail.find('>')?;
    Some(i + close + 1)
}

pub fn bridge_script() -> String {
    format!(
        r#"(() => {{
const channel = "{BRIDGE_CHANNEL}";
const stateGlobal = "{STATE_GLOBAL}";
const post = (message) => {{ try {{ parent.postMessage({{ channel, ...message }}, "*"); }} catch {{}} }};
const here = String(location.href);
const herePath = String(location.pathname || "");
const unaddressed = (text) => {{
  let out = String(text);
  if (here) out = out.split(here).join("widget");
  if (herePath && herePath.includes("/widgets/frame/")) out = out.split(herePath).join("widget");
  return out.replace(/https?:\/\/[^\s"'<>)]*\/widgets\/frame\/[^\s"'<>)]*/g, "widget");
}};
const formatText = (values) => unaddressed(values.map((value) => {{
  try {{ return typeof value === "string" ? value : value instanceof Error ? String(value.stack || value) : JSON.stringify(value); }}
  catch {{ return String(value); }}
}}).join(" ")).slice(0, {ERROR_MAX});
const reportError = (source, values) => post({{ kind: "error", source, text: formatText(values) }});
const originalConsoleError = console.error;
console.error = (...values) => {{ reportError("console", values); originalConsoleError.apply(console, values); }};
addEventListener("error", (event) => reportError("uncaught", [event.error || event.message, event.filename ? event.filename + ":" + event.lineno + ":" + event.colno : ""].filter(Boolean)));
addEventListener("unhandledrejection", (event) => reportError("uncaught", [event.reason || "Unhandled promise rejection"]));
addEventListener("securitypolicyviolation", (event) => reportError("blocked", ["Blocked by the widget's security policy:", event.violatedDirective, event.blockedURI || ""]));
const AsyncFunction = Object.getPrototypeOf(async function () {{}}).constructor;
const run = async (id, code) => {{
  try {{
    const value = await new AsyncFunction(code)();
    let json;
    try {{ json = value === undefined ? undefined : JSON.stringify(value); }}
    catch (err) {{ throw new Error("The value is not JSON: " + (err && err.message)); }}
    if (json !== undefined && json.length > {RUN_VALUE_MAX}) {{
      post({{ kind: "answer", id, ok: false, error: "The value is " + json.length + " characters of JSON; at most {RUN_VALUE_MAX}" }});
      return;
    }}
    post({{ kind: "answer", id, ok: true, json }});
  }} catch (err) {{
    post({{ kind: "answer", id, ok: false, error: unaddressed(String((err && err.stack) || err)).slice(0, {ERROR_MAX}) }});
  }}
}};
const sending = new Map();
const downloading = new Map();
let seq = 0;
const nextId = () => {{ seq += 1; return seq + "-" + Date.now().toString(36) + "-" + Math.random().toString(36).slice(2); }};
const stateHeard = [];
let stateImpl;
const early = {{ watches: [], gets: [], changes: [] }};
const state = Object.freeze({{
  get value() {{ return stateImpl ? stateImpl.value : undefined; }},
  get revision() {{ return stateImpl ? stateImpl.revision : 0; }},
  get() {{
    if (stateImpl) return stateImpl.get();
    return new Promise((resolve, reject) => early.gets.push({{ resolve, reject }}));
  }},
  watch(fn) {{
    if (!(fn instanceof Function)) return () => {{}};
    if (stateImpl) return stateImpl.watch(fn);
    const entry = {{ fn, unsub: null, active: true }};
    early.watches.push(entry);
    return () => {{ entry.active = false; if (entry.unsub) entry.unsub(); }};
  }},
  change(fn) {{
    if (stateImpl) return stateImpl.change(fn);
    return new Promise((resolve, reject) => early.changes.push({{ fn, resolve, reject }}));
  }},
}});
const startState = (code) => {{
  if (stateImpl) return;
  try {{
    (new Function(code))();
    const factory = globalThis[stateGlobal];
    delete globalThis[stateGlobal];
    if (!(factory instanceof Function)) throw new Error("state module missing factory");
    stateImpl = factory({{
      post: (msg) => post(msg),
      onMessage: (fn) => stateHeard.push(fn),
      nextId,
    }});
    for (const w of early.watches) {{
      if (w.active) w.unsub = stateImpl.watch(w.fn);
    }}
    early.watches.length = 0;
    for (const g of early.gets) {{
      stateImpl.get().then(g.resolve, g.reject);
    }}
    early.gets.length = 0;
    for (const c of early.changes) {{
      stateImpl.change(c.fn).then(c.resolve, c.reject);
    }}
    early.changes.length = 0;
  }} catch (err) {{
    reportError("uncaught", [err]);
  }}
}};
let people = Object.freeze([]);
let peopleKnown = false;
const presenceWatchers = new Set();
let presenceJson;
let presenceTimer;
let presenceSent = 0;
const presenceFlush = () => {{
  presenceTimer = undefined;
  if (presenceJson === undefined) return;
  const json = presenceJson;
  presenceJson = undefined;
  presenceSent = Date.now();
  post({{ kind: "presence-set", json }});
}};
const presence = Object.freeze({{
  get people() {{ return people; }},
  get me() {{ return people.find((p) => p.me); }},
  watch(fn) {{
    if (!(fn instanceof Function)) return () => {{}};
    presenceWatchers.add(fn);
    if (peopleKnown) {{ try {{ fn(people); }} catch (err) {{ console.error(err); }} }}
    return () => presenceWatchers.delete(fn);
  }},
  set(value) {{
    let json;
    try {{ json = JSON.stringify(value === undefined ? null : value); }}
    catch (err) {{ throw new Error("pi.presence.set: the value is not JSON: " + (err && err.message)); }}
    if (json.length > {PRESENCE_MAX}) {{
      throw new Error("pi.presence.set: the value is " + json.length + " characters of JSON; at most {PRESENCE_MAX}");
    }}
    presenceJson = json;
    if (presenceTimer !== undefined) return;
    const wait = Math.max(0, presenceSent + {PRESENCE_MS} - Date.now());
    presenceTimer = setTimeout(presenceFlush, wait);
  }},
}});
addEventListener("message", (event) => {{
  if (event.source !== parent) return;
  const message = event.data;
  if (!message || message.channel !== channel) return;
  if (message.kind === "state-module" && typeof message.code === "string") startState(message.code);
  if (message.kind === "presence" && Array.isArray(message.people)) {{
    people = Object.freeze(message.people);
    peopleKnown = true;
    for (const watcher of [...presenceWatchers]) {{ try {{ watcher(people); }} catch (err) {{ console.error(err); }} }}
  }}
  if (message.kind === "state" || message.kind === "changed") {{
    for (const heard of stateHeard) heard(message);
  }}
  if (message.kind === "run" && typeof message.id === "string" && typeof message.code === "string") run(message.id, message.code);
  if (message.kind === "sent" && sending.has(message.id)) {{
    const pending = sending.get(message.id);
    sending.delete(message.id);
    if (message.ok) pending.resolve(); else pending.reject(new Error(String(message.error)));
  }}
  if (message.kind === "downloaded" && downloading.has(message.id)) {{
    const pending = downloading.get(message.id);
    downloading.delete(message.id);
    if (message.ok) pending.resolve(message.saved === true); else pending.reject(new Error(String(message.error)));
  }}
}});
const send = (value) => new Promise((resolve, reject) => {{
  let json;
  try {{ json = JSON.stringify(value); }} catch (err) {{ reject(err); return; }}
  if (json === undefined) {{ reject(new Error("pi.send: the value is not JSON")); return; }}
  if (json.length > {SEND_MAX}) {{ reject(new Error("pi.send: the value is " + json.length + " characters of JSON; at most {SEND_MAX}")); return; }}
  const id = nextId();
  sending.set(id, {{ resolve, reject }});
  post({{ kind: "send", id, json }});
}});
const download = (file, name) => new Promise((resolve, reject) => {{
  if (!(file instanceof Blob)) {{ reject(new Error("pi.download: the file is not a Blob")); return; }}
  if (typeof name !== "string") {{ reject(new Error("pi.download: the name is not a string")); return; }}
  const id = nextId();
  downloading.set(id, {{ resolve, reject }});
  post({{ kind: "download", id, file, name }});
}});
Object.defineProperty(globalThis, "pi", {{ value: Object.freeze({{ send, download, state, presence }}), enumerable: false }});
post({{ kind: "ready" }});
}})();"#
    )
}
