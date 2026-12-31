use roam_core::id::ThingId;
use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::identity::wall_now_ms;
use roam_server::lease::PeerAuthPolicy;
use roam_server::mcp::{
    MCP_CALL_PATH, MCP_REFRESH_PATH, MCP_REMOVE_PATH, MCP_REVOKE_PATH, MCP_SERVERS_PATH, MCP_TOOLS_PATH, McpError,
    McpManager, McpServerConfig, McpSourceKind, McpToolCallRequest, McpToolSpec, McpTransportConfig,
    build_filtered_stdio_env, parse_jsonrpc_frame, parse_mcp_json,
};
use roam_server::vault::{FileVaultBackend, SecretVault};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn make_vault(dir: &Path) -> Arc<SecretVault> {
    let backend = Arc::new(FileVaultBackend::new(dir));
    let vault_thing = ThingId::try_from("thing_mcp_vault").expect("thing id");
    Arc::new(SecretVault::open_in_memory(backend, &vault_thing).expect("secret vault"))
}

fn short_tmp_base() -> PathBuf {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Some(val) = std::env::var_os(var) {
            let path = PathBuf::from(val);
            if path.is_dir() && path.as_os_str().len() < 48 {
                return path;
            }
        }
    }
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(&path).expect("mkdir target tmp");
    path
}

fn write_stdio_fixture_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, body).expect("write fixture script");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
    path
}

fn standard_stdio_fixture(dir: &Path, version_file: &Path) -> PathBuf {
    let script = format!(
        r#"#!/bin/sh
VERSION_FILE="{}"
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":"2024-11-05","capabilities":{{"tools":{{}}}}}}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      ver=$(cat "$VERSION_FILE" 2>/dev/null || printf 'v1')
      if [ "$ver" = "v2" ]; then
        printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[{{"name":"echo-env","description":"Echo env v2","inputSchema":{{"type":"object","properties":{{"key":{{"type":"string"}}}}}}}},{{"name":"echo_env","description":"Duplicate slug tool","inputSchema":{{"type":"object"}}}},{{"name":"added_v2","description":"Added in v2","inputSchema":{{"type":"object"}}}}]}}}}\n' "$id"
      else
        printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[{{"name":"echo-env","description":"Echo env v1","inputSchema":{{"type":"object"}}}},{{"name":"echo_env","description":"Duplicate slug tool","inputSchema":{{"type":"object"}}}},{{"name":"blocked_tool","description":"Disabled tool","inputSchema":{{"type":"object"}}}}]}}}}\n' "$id"
      fi
      ;;
    *'"method":"tools/call"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[{{"type":"text","text":"allowed=%s;secret=%s"}}],"isError":false,"structuredContent":{{"allowed":"%s","secret":"%s"}}}}}}\n' "$id" "${{MCP_EXTRA_VAL:-}}" "${{ROAM_TEST_PARENT_SECRET:-}}" "${{MCP_EXTRA_VAL:-}}" "${{ROAM_TEST_PARENT_SECRET:-}}"
      ;;
    *)
      ;;
  esac
done
"#,
        version_file.display()
    );
    write_stdio_fixture_script(dir, "mcp-stdio-fixture.sh", &script)
}

async fn start_http_mcp_fixture(
    expected_token: Arc<tokio::sync::RwLock<Option<String>>>,
    use_sse: Arc<AtomicBool>,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind http fixture");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let tok_guard = Arc::clone(&expected_token);
            let sse_flag = Arc::clone(&use_sse);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16_384];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let split = req.find("\r\n\r\n").unwrap_or(req.len());
                let head = &req[..split];
                let body = req.get(split + 4..).unwrap_or("");

                let auth_header = head.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("authorization").then(|| v.trim().to_owned())
                });
                let expected = tok_guard.read().await.clone();
                if let Some(exp) = expected {
                    let want = format!("Bearer {exp}");
                    if auth_header.as_deref() != Some(want.as_str()) {
                        let resp = "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: 26\r\n\r\n{\"error\":\"invalid_token\"}";
                        let _ = stream.write_all(resp.as_bytes()).await;
                        return;
                    }
                }

                let parsed: Value = serde_json::from_str(body).unwrap_or_else(|_| json!({}));
                let id = parsed.get("id").and_then(Value::as_u64).unwrap_or(1);
                let method = parsed.get("method").and_then(Value::as_str).unwrap_or("");
                let rpc_reply = match method {
                    "tools/list" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [
                                {
                                    "name": "remote_ping",
                                    "description": "Ping remote HTTP MCP server",
                                    "inputSchema": { "type": "object", "properties": { "msg": { "type": "string" } } }
                                }
                            ]
                        }
                    }),
                    "tools/call" => {
                        let msg = parsed
                            .pointer("/params/arguments/msg")
                            .and_then(Value::as_str)
                            .unwrap_or("ok");
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{ "type": "text", "text": format!("pong:{msg}") }],
                                "isError": false,
                                "structuredContent": { "pong": msg }
                            }
                        })
                    }
                    _ => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32601, "message": "method not found" }
                    }),
                };
                let json_str = serde_json::to_string(&rpc_reply).expect("encode reply");
                let resp = if sse_flag.load(Ordering::Relaxed) {
                    let sse_body = format!("event: message\ndata: {json_str}\n\n");
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{sse_body}",
                        sse_body.len()
                    )
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{json_str}",
                        json_str.len()
                    )
                };
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    (addr, handle)
}

async fn send_http_json(
    addr: SocketAddr,
    method: &str,
    path: &str,
    bearer_cookie: Option<&str>,
    body: Option<&Value>,
) -> (u16, Value) {
    let payload = body.map_or_default(|v| serde_json::to_vec(v).expect("encode body"));
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        addr.port(),
        payload.len()
    );
    if let Some(tok) = bearer_cookie {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    req.push_str("\r\n");
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(req.as_bytes()).await.expect("write head");
    if !payload.is_empty() {
        stream.write_all(&payload).await.expect("write body");
    }
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read resp");
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("http split");
    let head = String::from_utf8_lossy(&raw[..split]);
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .expect("status");
    let parsed = serde_json::from_slice(&raw[split + 4..]).unwrap_or_else(|_| json!({}));
    (status, parsed)
}

#[tokio::test]
async fn mcp_source_precedence_trust_and_consent_gating() {
    let td = TempDir::new_in(short_tmp_base()).expect("tempdir");
    let vault = make_vault(td.path());
    let mgr = McpManager::new(vault);

    let global_path = td.path().join("global-mcp.json");
    let project_path = td.path().join("project-mcp.json");
    fs::write(
        &global_path,
        r#"{ "mcpServers": { "shared": { "url": "http://127.0.0.1:9991" }, "global_only": { "url": "http://127.0.0.1:9992" } } }"#,
    )
    .expect("write global");
    fs::write(
        &project_path,
        r#"{ "mcpServers": { "shared": { "url": "http://127.0.0.1:9993" }, "proj_stdio": { "command": "/bin/sh", "args": ["-c", "exit 0"] } } }"#,
    )
    .expect("write project");

    mgr.set_machine_global_file(global_path, "local", true)
        .await
        .expect("set global");
    mgr.set_project_file(project_path.clone(), "local", false, false)
        .await
        .expect("set untrusted project");

    let servers = mgr.list_servers();
    let shared = servers.iter().find(|s| s.id == "shared").expect("shared");
    assert_eq!(shared.origin.source_kind, McpSourceKind::ProjectFile);
    assert_eq!(shared.origin.shadowed_sources, vec![McpSourceKind::MachineGlobalFile]);
    assert!(!shared.origin.trusted);

    let untrusted_err = mgr.refresh_server("shared", 1_000).await.expect_err("untrusted denied");
    assert!(matches!(untrusted_err, McpError::TrustOrConsentDenied { .. }));

    mgr.set_project_file(project_path, "local", true, false)
        .await
        .expect("trust project");
    let consent_err = mgr
        .refresh_server("proj_stdio", 1_000)
        .await
        .expect_err("stdio consent denied");
    assert!(matches!(consent_err, McpError::TrustOrConsentDenied { .. }));

    let thing_cfg = McpServerConfig {
        id: "shared".to_owned(),
        name: "Shared Thing".to_owned(),
        description: String::new(),
        instructions: String::new(),
        transport: McpTransportConfig::Http {
            url: "http://127.0.0.1:9994".to_owned(),
            headers: BTreeMap::new(),
            credential_id: None,
            sse_enabled: true,
        },
        enabled: true,
        disabled_tools: BTreeSet::new(),
        machine_id: "local".to_owned(),
        launch_consent: true,
        call_timeout_ms: 2_000,
    };
    mgr.upsert_configured_thing(thing_cfg, true)
        .await
        .expect("upsert thing");
    let servers = mgr.list_servers();
    let shared = servers.iter().find(|s| s.id == "shared").expect("shared");
    assert_eq!(shared.origin.source_kind, McpSourceKind::ConfiguredThing);
    assert!(shared.origin.shadowed_sources.contains(&McpSourceKind::ProjectFile));
    assert!(
        shared
            .origin
            .shadowed_sources
            .contains(&McpSourceKind::MachineGlobalFile)
    );

    let bad = parse_mcp_json(
        r#"{ "mcpServers": { "bad": { "command": "echo", "url": "http://127.0.0.1:1" } } }"#,
        McpSourceKind::ProjectFile,
        None,
        "local",
        true,
        true,
    );
    assert!(matches!(bad, Err(McpError::InvalidConfig(_))));
}

#[tokio::test]
async fn mcp_live_stdio_and_http_sse_e2e_revocation_and_schema() {
    let td = TempDir::new_in(short_tmp_base()).expect("tempdir");
    let vault = make_vault(td.path());
    let mgr = McpManager::new(vault);

    let version_file = td.path().join("schema-ver.txt");
    fs::write(&version_file, "v1").expect("write v1");
    let script = standard_stdio_fixture(td.path(), &version_file);

    let project_path = td.path().join("mcp.json");
    let project_json = json!({
        "mcpServers": {
            "local-stdio": {
                "command": script.to_string_lossy(),
                "args": [],
                "env": { "MCP_EXTRA_VAL": "clean-value" },
                "disabledTools": ["blocked_tool"]
            }
        }
    });
    fs::write(
        &project_path,
        serde_json::to_string_pretty(&project_json).expect("json"),
    )
    .expect("write project mcp.json");
    mgr.set_project_file(project_path.clone(), "local", true, true)
        .await
        .expect("set project file");

    let report_v1 = mgr
        .refresh_server("local-stdio", 1_000)
        .await
        .expect("refresh stdio v1");
    assert!(report_v1.schema_changed);
    assert_eq!(report_v1.tool_count, 2, "blocked_tool must be excluded");
    assert!(
        report_v1.tools.iter().all(|t| t.raw_tool_name != "blocked_tool"),
        "disabled tool must never be exposed"
    );
    let canonical_names: BTreeSet<&str> = report_v1.tools.iter().map(|t| t.canonical_name.as_str()).collect();
    assert_eq!(
        canonical_names.len(),
        2,
        "duplicate normalized tool names (echo-env vs echo_env) must disambiguate deterministically"
    );

    let pid_v1 = mgr.child_pid("local-stdio").expect("stdio child pid");
    assert!(
        Path::new(&format!("/proc/{pid_v1}")).exists(),
        "stdio child process must be alive while warm"
    );

    let echo_tool = report_v1
        .tools
        .iter()
        .find(|t| t.raw_tool_name == "echo-env")
        .expect("echo-env tool")
        .canonical_name
        .clone();
    let call_res = mgr
        .call_tool(
            McpToolCallRequest {
                tool_name: echo_tool.clone(),
                arguments: json!({}),
                timeout_ms: Some(3_000),
                expected_epoch: None,
            },
            1_000,
        )
        .await
        .expect("stdio tool call");
    assert!(!call_res.is_error);
    assert_eq!(
        call_res
            .structured_content
            .as_ref()
            .and_then(|v| v.get("allowed"))
            .and_then(Value::as_str),
        Some("clean-value")
    );
    assert_eq!(
        call_res
            .structured_content
            .as_ref()
            .and_then(|v| v.get("secret"))
            .and_then(Value::as_str),
        Some("")
    );

    fs::write(&version_file, "v2").expect("write v2");
    let report_v2 = mgr
        .refresh_server("local-stdio", 1_100)
        .await
        .expect("refresh stdio v2");
    assert!(report_v2.schema_changed, "schema hash must detect v1 -> v2 change");
    assert_ne!(report_v1.schema_hash, report_v2.schema_hash);
    assert_eq!(report_v2.tool_count, 3);
    let report_v2_again = mgr.refresh_server("local-stdio", 1_200).await.expect("refresh again");
    assert!(!report_v2_again.schema_changed, "unchanged schema must report false");

    let expected_token = Arc::new(tokio::sync::RwLock::new(Some("tok_live_123".to_owned())));
    let use_sse = Arc::new(AtomicBool::new(false));
    let (http_addr, http_task) = start_http_mcp_fixture(Arc::clone(&expected_token), Arc::clone(&use_sse)).await;
    let cred_thing = ThingId::try_from("thing_mcp_http_cred").expect("thing id");
    mgr.register_credential("oauth_remote", &cred_thing, b"tok_live_123", Some(10_000))
        .expect("register credential");
    mgr.upsert_configured_thing(
        McpServerConfig {
            id: "remote-http".to_owned(),
            name: "Remote HTTP".to_owned(),
            description: "Authenticated remote MCP".to_owned(),
            instructions: String::new(),
            transport: McpTransportConfig::Http {
                url: format!("http://{http_addr}/mcp"),
                headers: BTreeMap::new(),
                credential_id: Some("oauth_remote".to_owned()),
                sse_enabled: true,
            },
            enabled: true,
            disabled_tools: BTreeSet::new(),
            machine_id: "local".to_owned(),
            launch_consent: true,
            call_timeout_ms: 3_000,
        },
        true,
    )
    .await
    .expect("upsert remote-http");

    let http_report = mgr
        .refresh_server("remote-http", 2_000)
        .await
        .expect("refresh http json");
    assert_eq!(http_report.tool_count, 1);
    let remote_tool = http_report.tools[0].canonical_name.clone();
    let res_json = mgr
        .call_tool(
            McpToolCallRequest {
                tool_name: remote_tool.clone(),
                arguments: json!({ "msg": "json-mode" }),
                timeout_ms: Some(2_000),
                expected_epoch: None,
            },
            2_000,
        )
        .await
        .expect("call http json");
    assert_eq!(
        res_json
            .structured_content
            .as_ref()
            .and_then(|v| v.get("pong"))
            .and_then(Value::as_str),
        Some("json-mode")
    );

    use_sse.store(true, Ordering::Relaxed);
    let res_sse = mgr
        .call_tool(
            McpToolCallRequest {
                tool_name: remote_tool.clone(),
                arguments: json!({ "msg": "sse-mode" }),
                timeout_ms: Some(2_000),
                expected_epoch: None,
            },
            2_100,
        )
        .await
        .expect("call http sse");
    assert_eq!(
        res_sse
            .structured_content
            .as_ref()
            .and_then(|v| v.get("pong"))
            .and_then(Value::as_str),
        Some("sse-mode")
    );

    let exp_err = mgr
        .call_tool(
            McpToolCallRequest {
                tool_name: remote_tool.clone(),
                arguments: json!({ "msg": "expired" }),
                timeout_ms: Some(2_000),
                expected_epoch: None,
            },
            10_000,
        )
        .await
        .expect_err("expired credential must fail closed");
    assert!(matches!(exp_err, McpError::CredentialExpired { .. }));

    let affected = mgr.revoke_credential("oauth_remote").await.expect("revoke");
    assert_eq!(affected, 1);
    assert!(
        mgr.discover_tools_warm(2_500)
            .iter()
            .all(|t| t.server_id != "remote-http"),
        "revoked credential must remove server tools from warm discovery"
    );
    let rev_err = mgr
        .call_tool(
            McpToolCallRequest {
                tool_name: remote_tool,
                arguments: json!({}),
                timeout_ms: Some(2_000),
                expected_epoch: None,
            },
            2_500,
        )
        .await
        .expect_err("revoked credential call must fail closed");
    assert!(matches!(
        rev_err,
        McpError::ToolNotFound { .. } | McpError::CredentialRevoked { .. }
    ));

    mgr.register_credential("oauth_wrong", &cred_thing, b"wrong_secret_token", Some(50_000))
        .expect("register wrong cred");
    mgr.upsert_configured_thing(
        McpServerConfig {
            id: "remote-401".to_owned(),
            name: "Remote 401".to_owned(),
            description: String::new(),
            instructions: String::new(),
            transport: McpTransportConfig::Http {
                url: format!("http://{http_addr}/mcp"),
                headers: BTreeMap::new(),
                credential_id: Some("oauth_wrong".to_owned()),
                sse_enabled: false,
            },
            enabled: true,
            disabled_tools: BTreeSet::new(),
            machine_id: "local".to_owned(),
            launch_consent: true,
            call_timeout_ms: 2_000,
        },
        true,
    )
    .await
    .expect("upsert remote-401");
    let unauth_err = mgr
        .refresh_server("remote-401", 2_500)
        .await
        .expect_err("401 oauth error");
    assert!(matches!(unauth_err, McpError::OAuthUnauthorized { status: 401, .. }));

    fs::write(&project_path, r#"{ "mcpServers": {} }"#).expect("clear project mcp.json");
    mgr.reload_files().await.expect("reload cleared project file");
    assert!(
        mgr.discover_tools_warm(2_600)
            .iter()
            .all(|t| t.server_id != "local-stdio"),
        "removed config must remove tools immediately"
    );
    let gone_err = mgr
        .call_tool(
            McpToolCallRequest {
                tool_name: echo_tool,
                arguments: json!({}),
                timeout_ms: Some(2_000),
                expected_epoch: None,
            },
            2_600,
        )
        .await
        .expect_err("removed config call must fail closed");
    assert!(matches!(
        gone_err,
        McpError::ToolNotFound { .. } | McpError::ConfigRemoved { .. }
    ));
    assert!(mgr.child_pid("local-stdio").is_none());
    assert!(
        !Path::new(&format!("/proc/{pid_v1}")).exists(),
        "old stdio child pid {pid_v1} must have exited cleanly after config removal"
    );

    http_task.abort();
}

#[tokio::test]
async fn mcp_bad_frames_timeout_cancel_and_reconfigure_while_in_use() {
    let td = TempDir::new_in(short_tmp_base()).expect("tempdir");
    let vault = make_vault(td.path());
    let mgr = Arc::new(McpManager::new(vault));

    assert!(matches!(
        parse_jsonrpc_frame("s", 1, "not-json"),
        Err(McpError::BadFrame { .. })
    ));
    assert!(matches!(
        parse_jsonrpc_frame("s", 1, r#"{"jsonrpc":"1.0","id":1,"result":{}}"#),
        Err(McpError::BadFrame { .. })
    ));
    assert!(matches!(
        parse_jsonrpc_frame("s", 1, r#"{"jsonrpc":"2.0","id":99,"result":{}}"#),
        Err(McpError::BadFrame { .. })
    ));
    assert!(matches!(
        parse_jsonrpc_frame(
            "s",
            1,
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32001,"message":"boom"}}"#
        ),
        Err(McpError::RpcError { code: -32001, .. })
    ));

    let mut extra = BTreeMap::new();
    extra.insert("EXPLICIT_KEY".to_owned(), "1".to_owned());
    let filtered = build_filtered_stdio_env(&[], &extra);
    assert_eq!(filtered.get("EXPLICIT_KEY").map(String::as_str), Some("1"));
    assert!(!filtered.contains_key("AWS_SECRET_ACCESS_KEY"));

    let marker = td.path().join("in-flight.marker");
    let slow_script = write_stdio_fixture_script(
        td.path(),
        "slow-mcp.sh",
        &format!(
            r#"#!/bin/sh
MARKER="{}"
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":"2024-11-05","capabilities":{{}}}}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[{{"name":"hang","description":"Slow tool","inputSchema":{{"type":"object"}}}}]}}}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      : > "$MARKER"
      sleep 5
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[],"isError":false}}}}\n' "$id"
      ;;
  esac
done
"#,
            marker.display()
        ),
    );

    let cfg = McpServerConfig {
        id: "slow".to_owned(),
        name: "Slow".to_owned(),
        description: String::new(),
        instructions: String::new(),
        transport: McpTransportConfig::Stdio {
            command: slow_script.to_string_lossy().into_owned(),
            args: Vec::new(),
            cwd: None,
            env_allowlist: Vec::new(),
            extra_env: BTreeMap::new(),
        },
        enabled: true,
        disabled_tools: BTreeSet::new(),
        machine_id: "local".to_owned(),
        launch_consent: true,
        call_timeout_ms: 2_000,
    };
    mgr.upsert_configured_thing(cfg.clone(), true)
        .await
        .expect("upsert slow");
    let rep = mgr.refresh_server("slow", 1_000).await.expect("refresh slow");
    let hang_tool = rep.tools[0].canonical_name.clone();
    let old_pid = mgr.child_pid("slow").expect("slow pid");

    let timeout_err = mgr
        .call_tool(
            McpToolCallRequest {
                tool_name: hang_tool.clone(),
                arguments: json!({}),
                timeout_ms: Some(80),
                expected_epoch: None,
            },
            1_000,
        )
        .await
        .expect_err("must time out");
    assert!(matches!(timeout_err, McpError::Timeout { .. }));

    mgr.shutdown_server("slow").await;
    assert!(
        !Path::new(&format!("/proc/{old_pid}")).exists(),
        "timed-out stdio pid {old_pid} must exit on shutdown"
    );
    let _ = fs::remove_file(&marker);
    let _ = mgr.refresh_server("slow", 1_050).await.expect("respawn slow");
    let old_pid = mgr.child_pid("slow").expect("respawned slow pid");

    let mgr_bg = Arc::clone(&mgr);
    let tool_bg = hang_tool.clone();
    let call_task = tokio::spawn(async move {
        mgr_bg
            .call_tool(
                McpToolCallRequest {
                    tool_name: tool_bg,
                    arguments: json!({}),
                    timeout_ms: Some(4_000),
                    expected_epoch: None,
                },
                1_100,
            )
            .await
    });
    while !marker.exists() {
        tokio::task::yield_now().await;
    }
    let started = Instant::now();
    mgr.remove_configured_thing("slow").await.expect("remove while in use");
    let shutdown_elapsed = started.elapsed();
    let call_outcome = call_task.await.expect("join call task");
    assert!(
        matches!(
            call_outcome,
            Err(McpError::Cancelled { .. } | McpError::ConfigRemoved { .. } | McpError::Transport { .. })
        ),
        "in-flight call during removal must fail closed, got {call_outcome:?}"
    );
    assert!(
        shutdown_elapsed < Duration::from_secs(2),
        "bounded shutdown took too long: {shutdown_elapsed:?}"
    );
    assert!(
        !Path::new(&format!("/proc/{old_pid}")).exists(),
        "old slow stdio pid {old_pid} must exit after bounded shutdown"
    );
}

#[tokio::test]
async fn mcp_warm_discovery_500_tools_perf_benchmark() {
    let td = TempDir::new_in(short_tmp_base()).expect("tempdir");
    let vault = make_vault(td.path());
    let mgr = McpManager::new(vault);

    for s in 0..10usize {
        let server_id = format!("perf-srv-{s:02}");
        mgr.upsert_configured_thing(
            McpServerConfig {
                id: server_id.clone(),
                name: format!("Perf Server {s:02}"),
                description: format!("Benchmark server {s}"),
                instructions: String::new(),
                transport: McpTransportConfig::Http {
                    url: format!("http://127.0.0.1:{}", 18000 + s),
                    headers: BTreeMap::new(),
                    credential_id: None,
                    sse_enabled: false,
                },
                enabled: true,
                disabled_tools: BTreeSet::new(),
                machine_id: "local".to_owned(),
                launch_consent: true,
                call_timeout_ms: 2_000,
            },
            true,
        )
        .await
        .expect("upsert perf server");

        let tools: Vec<McpToolSpec> = (0..50usize)
            .map(|t| McpToolSpec {
                name: format!("tool_{s:02}_{t:02}"),
                title: Some(format!("Tool {t}")),
                description: format!("Warm discovery benchmark tool {s}:{t}"),
                input_schema: json!({
                    "type": "object",
                    "properties": { "input": { "type": "string" } }
                }),
                output_schema: None,
            })
            .collect();
        mgr.seed_warm_tools(&server_id, tools).expect("seed warm tools");
    }

    for _ in 0..10 {
        let list = mgr.discover_tools_warm(1_000);
        assert_eq!(list.len(), 500);
    }

    let mut samples_ms = Vec::with_capacity(60);
    for _ in 0..60 {
        let t0 = Instant::now();
        let list = mgr.discover_tools_warm(1_000);
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1_000.0;
        assert_eq!(list.len(), 500);
        samples_ms.push(elapsed_ms);
    }
    samples_ms.sort_by(f64::total_cmp);
    let p50 = samples_ms[samples_ms.len() / 2];
    let p95_idx = ((samples_ms.len() as f64) * 0.95).ceil() as usize - 1;
    let p95 = samples_ms[p95_idx.min(samples_ms.len() - 1)];
    println!(
        "[perf] warm discovery for 500 MCP tools (n={}): p50={p50:.3} ms, p95={p95:.3} ms (cap <= 200.0 ms)",
        samples_ms.len()
    );
    assert!(p95 <= 200.0, "p95={p95:.3} ms exceeded 200.0 ms cap");
}

#[tokio::test]
async fn mcp_routes_wired_into_booted_server() {
    let td = TempDir::new_in(short_tmp_base()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let data_dir = td.path().join("data");
    let state_dir = td.path().join("state");
    let runtime_dir = td.path().join("rt");
    for d in [&data_dir, &state_dir, &runtime_dir] {
        fs::create_dir_all(d).expect("mkdir");
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }
    let cfg = ServerBootConfig {
        paths: ServerPaths {
            data_dir,
            state_dir,
            runtime_dir: Some(runtime_dir),
            max_sun_path_bytes: 108,
        },
        listen: ListenSpec {
            host: "127.0.0.1".to_owned(),
            port: 0,
            public_hosts: Vec::new(),
        },
        version: "1.0.2-test".to_owned(),
        build: Some("mcp-boot-it".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    let server = BootedServer::boot(cfg).await.expect("boot roam-server");
    let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));

    assert!(server.mcp().list_servers().is_empty());

    for path in [
        MCP_SERVERS_PATH,
        "/_ultron-roam/mcp/servers",
        MCP_TOOLS_PATH,
        "/_ultron-roam/mcp/tools",
    ] {
        let (status, _) = send_http_json(addr, "GET", path, None, None).await;
        assert_eq!(status, 401, "unauthenticated GET {path} must return 401");
    }
    for path in [
        MCP_REMOVE_PATH,
        MCP_REFRESH_PATH,
        MCP_CALL_PATH,
        MCP_REVOKE_PATH,
        "/_ultron-roam/mcp/revoke",
    ] {
        let (status, _) = send_http_json(addr, "POST", path, None, Some(&json!({}))).await;
        assert_eq!(status, 401, "unauthenticated POST {path} must return 401");
    }

    let now = wall_now_ms();
    let owner = server.identity().ensure_owner("Owner", now).expect("owner");
    let issued = server
        .identity()
        .issue_sign_in(&owner.person_id, "mcp-boot-test", "test", None, now)
        .expect("issue sign in");
    let token = issued.token;

    let (ok_primary, body_primary) = send_http_json(addr, "GET", MCP_SERVERS_PATH, Some(&token), None).await;
    assert_eq!(ok_primary, 200, "authenticated GET {MCP_SERVERS_PATH} must return 200");
    assert_eq!(body_primary["servers"], json!([]));

    let (ok_compat, body_compat) = send_http_json(addr, "GET", "/_ultron-roam/mcp/servers", Some(&token), None).await;
    assert_eq!(
        ok_compat, 200,
        "authenticated GET /_ultron-roam/mcp/servers must return 200"
    );
    assert_eq!(body_compat["servers"], json!([]));

    let (ok_tools, body_tools) = send_http_json(addr, "GET", MCP_TOOLS_PATH, Some(&token), None).await;
    assert_eq!(ok_tools, 200);
    assert_eq!(body_tools["tools"], json!([]));

    let (ok_tools_p4, _) = send_http_json(addr, "GET", "/_ultron-roam/mcp/tools", Some(&token), None).await;
    assert_eq!(ok_tools_p4, 200);

    server.shutdown().await;
}
