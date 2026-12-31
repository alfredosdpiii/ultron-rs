//! Out-of-process third-party v1 JS/TS plugin host, transactional bridge, and HTTP route mounting.

pub mod host;
pub mod protocol;
pub mod tx;

pub use host::{
    ActionInvocationResult, GUEST_HOST_SCRIPT_ENV, GuestProcessHandle, IpcBenchReport, LoadedThirdPartyPlugin,
    OfferInvocationResult, TRUSTED_PLUGINS_ENV, ThirdPartyNodeHost, resolve_guest_host_script,
    trusted_plugin_dirs_from_env,
};
pub use protocol::{
    BridgeError, BridgeTxId, GuestFrame, MAX_BRIDGE_FRAME_BYTES, RefusalCode, decode_ndjson_frame, encode_ndjson_frame,
};
pub use tx::{BridgeTxState, BridgeTxTable, DEFAULT_MAX_OPEN_TX};

use crate::http::{HttpRouter, RoamHttpResponse};
use serde_json::{Value, json};
use std::sync::Arc;

const PLUGIN_VIEW_HTML: &str = r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>__TITLE__</title></head>
<body>
<main data-plugin-id="__PID__" data-revision="0" data-render-count="0" data-generation="1" data-server-pid="0" data-web-hash="">
  <h1>__TITLE__</h1>
  <p data-testid="plugin-id">__PID__</p>
  <p data-testid="generation">gen_1</p>
  <p data-testid="server-pid">0</p>
  <p data-testid="revision">0</p>
  <p data-testid="count">0</p>
  <p data-testid="offer-summary"></p>
  <p data-testid="web-source-preview"></p>
  <button data-testid="action-btn" type="button">Run Action</button>
  <button data-testid="offer-btn" type="button">Invoke Offer</button>
</main>
<script>
const main = document.querySelector("main");
const genEl = document.querySelector('[data-testid="generation"]');
const pidEl = document.querySelector('[data-testid="server-pid"]');
const revEl = document.querySelector('[data-testid="revision"]');
const countEl = document.querySelector('[data-testid="count"]');
const offerEl = document.querySelector('[data-testid="offer-summary"]');
const webPreviewEl = document.querySelector('[data-testid="web-source-preview"]');
let renderCount = 0;
let activeGen = 1;

function applySnapshot(revision, state, summary) {
  renderCount += 1;
  main.dataset.revision = String(revision);
  main.dataset.renderCount = String(renderCount);
  revEl.textContent = String(revision);
  countEl.textContent = String(state && state.count != null ? state.count : 0);
  if (summary !== undefined) {
    offerEl.textContent = typeof summary === "string" ? summary : JSON.stringify(summary);
  }
}

async function refreshWebBundle(genNum) {
  const res = await fetch("/_ultron-roam/plugins/__PID__/web.js?gen=" + genNum, { cache: "no-store" });
  if (res.ok) {
    const text = await res.text();
    main.dataset.webHash = String(text.length);
    webPreviewEl.textContent = text;
  }
}

async function pollGeneration() {
  try {
    const res = await fetch("/_ultron-roam/control/generation", { cache: "no-store" });
    if (!res.ok) return;
    const ev = await res.json();
    if (ev.serverPid) {
      main.dataset.serverPid = String(ev.serverPid);
      pidEl.textContent = String(ev.serverPid);
    }
    if (ev.generationNum && ev.generationNum > activeGen) {
      activeGen = ev.generationNum;
      main.dataset.generation = String(ev.generationNum);
      genEl.textContent = ev.generationId || ("gen_" + ev.generationNum);
      await refreshWebBundle(ev.generationNum);
    }
  } catch (err) {
    console.debug("generation poll retry", err);
  }
}

fetch("/_ultron-roam/plugins/__PID__/state", { cache: "no-store" })
  .then((r) => r.json())
  .then((d) => applySnapshot(d.revision, d.state));
refreshWebBundle(1).catch((err) => console.debug("initial web bundle", err));
pollGeneration().catch((err) => console.debug("initial generation poll", err));
setInterval(() => { pollGeneration().catch((err) => console.debug("generation poll", err)); }, 600);

document.querySelector('[data-testid="action-btn"]').addEventListener("click", async () => {
  const res = await fetch("/_ultron-roam/plugins/__PID__/action/__ACTION__", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ delta: 1 })
  });
  const data = await res.json();
  applySnapshot(data.revision, data.state, data.result && data.result.summary ? data.result.summary.label : data.result);
});

document.querySelector('[data-testid="offer-btn"]').addEventListener("click", async () => {
  const count = Number(countEl.textContent || "0");
  const res = await fetch("/_ultron-roam/plugins/__PID__/offer/__OFFER__", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ count })
  });
  const data = await res.json();
  offerEl.textContent = data.result && data.result.label ? data.result.label : JSON.stringify(data.result);
  revEl.textContent = String(data.revision);
  main.dataset.revision = String(data.revision);
});
</script>
</body>
</html>"#;

pub async fn mount_third_party_routes(router: &HttpRouter, host: Arc<ThirdPartyNodeHost>) {
    let loaded = host.list_plugins().await;
    let host_list = Arc::clone(&host);
    let _ = router.register_async_route(
        "pi.js-host",
        "GET",
        "/_ultron-roam/plugins/third-party",
        Arc::new(move |_req| {
            let h = Arc::clone(&host_list);
            Box::pin(async move {
                let plugins = h.list_plugins().await;
                RoamHttpResponse::ok_json(&json!({ "plugins": plugins }))
            })
        }),
    );

    for plugin in loaded {
        mount_single_plugin_routes(router, Arc::clone(&host), &plugin);
    }
}

fn mount_single_plugin_routes(router: &HttpRouter, host: Arc<ThirdPartyNodeHost>, plugin: &LoadedThirdPartyPlugin) {
    let pid = &plugin.plugin_id;
    let owner = format!("third-party:{pid}");

    register_state_route(router, Arc::clone(&host), &owner, pid);
    register_web_route(router, Arc::clone(&host), &owner, pid);
    register_view_route(router, &owner, plugin);
    for action in &plugin.actions {
        register_invoke_route(router, Arc::clone(&host), &owner, pid, action, true);
    }
    for offer in &plugin.offers {
        register_invoke_route(router, Arc::clone(&host), &owner, pid, offer, false);
    }
}

fn register_state_route(router: &HttpRouter, host: Arc<ThirdPartyNodeHost>, owner: &str, plugin_id: &str) {
    let pid = plugin_id.to_owned();
    let _ = router.register_async_route(
        owner.to_owned(),
        "GET",
        &format!("/_ultron-roam/plugins/{plugin_id}/state"),
        Arc::new(move |_req| {
            let h = Arc::clone(&host);
            let p = pid.clone();
            Box::pin(async move {
                match h.plugin_state(&p).await {
                    Ok((revision, state)) => RoamHttpResponse::ok_json(&json!({
                        "pluginId": p,
                        "revision": revision,
                        "state": state,
                    })),
                    Err(err) => RoamHttpResponse::error(500, &err.to_string()),
                }
            })
        }),
    );
}

fn register_web_route(router: &HttpRouter, host: Arc<ThirdPartyNodeHost>, owner: &str, plugin_id: &str) {
    let pid = plugin_id.to_owned();
    let _ = router.register_async_route(
        owner.to_owned(),
        "GET",
        &format!("/_ultron-roam/plugins/{plugin_id}/web.js"),
        Arc::new(move |_req| {
            let h = Arc::clone(&host);
            let p = pid.clone();
            Box::pin(async move {
                match h.read_web_bundle(&p).await {
                    Ok(code) => RoamHttpResponse::new(200, code.into_bytes())
                        .with_header("Content-Type", "application/javascript; charset=utf-8")
                        .with_header("Cache-Control", "no-store"),
                    Err(err) => RoamHttpResponse::error(404, &err.to_string()),
                }
            })
        }),
    );
}

fn register_view_route(router: &HttpRouter, owner: &str, plugin: &LoadedThirdPartyPlugin) {
    let view_html = render_third_party_plugin_view(plugin);
    let _ = router.register_route(
        owner.to_owned(),
        "GET",
        &format!("/_ultron-roam/plugins/{}/view", plugin.plugin_id),
        Arc::new(move |_req| {
            RoamHttpResponse::new(200, view_html.as_bytes().to_vec())
                .with_header("Content-Type", "text/html; charset=utf-8")
                .with_header("Cache-Control", "no-store")
        }),
    );
}

fn register_invoke_route(
    router: &HttpRouter,
    host: Arc<ThirdPartyNodeHost>,
    owner: &str,
    plugin_id: &str,
    name: &str,
    is_action: bool,
) {
    let pid = plugin_id.to_owned();
    let target = name.to_owned();
    let segment = if is_action { "action" } else { "offer" };
    let _ = router.register_async_route(
        owner.to_owned(),
        "POST",
        &format!("/_ultron-roam/plugins/{plugin_id}/{segment}/{name}"),
        Arc::new(move |req| {
            let payload: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            let h = Arc::clone(&host);
            let p = pid.clone();
            let t = target.clone();
            Box::pin(async move {
                let res = if is_action {
                    h.invoke_action(&p, &t, payload).await.map(|out| {
                        json!({
                            "ok": true,
                            "result": out.result,
                            "revision": out.revision,
                            "state": out.state,
                        })
                    })
                } else {
                    h.invoke_offer(&p, &t, payload).await.map(|out| {
                        json!({
                            "ok": true,
                            "result": out.result,
                            "revision": out.revision,
                            "state": out.state,
                        })
                    })
                };
                format_invocation_response(res)
            })
        }),
    );
}

fn format_invocation_response(res: Result<Value, BridgeError>) -> RoamHttpResponse {
    match res {
        Ok(body) => RoamHttpResponse::ok_json(&body),
        Err(err) => RoamHttpResponse::new(
            400,
            serde_json::to_vec(&json!({
                "ok": false,
                "code": err.code,
                "message": err.message,
            }))
            .unwrap_or_default(),
        )
        .with_header("Content-Type", "application/json; charset=utf-8"),
    }
}

fn render_third_party_plugin_view(plugin: &LoadedThirdPartyPlugin) -> String {
    let title = plugin
        .manifest
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(&plugin.plugin_id);
    let first_action = plugin.actions.first().map_or("increment", String::as_str);
    let first_offer = plugin.offers.first().map_or("summarize", String::as_str);
    PLUGIN_VIEW_HTML
        .replace("__TITLE__", title)
        .replace("__PID__", &plugin.plugin_id)
        .replace("__ACTION__", first_action)
        .replace("__OFFER__", first_offer)
}
