use roam_core::id::ThingId;
use roam_server::mcp::{McpError, McpManager, McpServerConfig, McpToolCallRequest, McpToolSpec, McpTransportConfig};
use roam_server::vault::{FileVaultBackend, SecretVault};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use tempfile::TempDir;

const SERVERS: [&str; 3] = ["srv-a", "srv-b", "srv-c"];
const TOOLS: [&str; 3] = ["alpha", "beta", "gamma"];

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn pick(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }
}

#[derive(Default)]
struct ModelServer {
    configured: bool,
    trusted: bool,
    cred_revoked: bool,
    cred_expires_at: Option<u64>,
    disabled_tools: BTreeSet<String>,
    seeded_tools: BTreeSet<String>,
}

async fn apply_fuzz_op(
    mgr: &McpManager,
    model: &mut BTreeMap<String, ModelServer>,
    cred_thing: &ThingId,
    rng: &mut XorShift64,
    now_ms: &mut u64,
) {
    let s_id = SERVERS[rng.pick(SERVERS.len())];
    let t_name = TOOLS[rng.pick(TOOLS.len())];
    let cred_id = format!("cred-{s_id}");
    match rng.pick(8) {
        0 => {
            let trusted = rng.pick(4) != 0;
            let cfg = McpServerConfig {
                id: s_id.to_owned(),
                name: s_id.to_owned(),
                description: String::new(),
                instructions: String::new(),
                transport: McpTransportConfig::Http {
                    url: "http://127.0.0.1:9".to_owned(),
                    headers: BTreeMap::new(),
                    credential_id: Some(cred_id),
                    sse_enabled: false,
                },
                enabled: true,
                disabled_tools: BTreeSet::new(),
                machine_id: "local".to_owned(),
                launch_consent: true,
                call_timeout_ms: 50,
            };
            mgr.upsert_configured_thing(cfg, trusted).await.expect("upsert");
            let m = model.get_mut(s_id).expect("model");
            m.configured = true;
            m.trusted = trusted;
            m.disabled_tools.clear();
        }
        1 => {
            let exp = Some(*now_ms + 500);
            mgr.register_credential(cred_id, cred_thing, b"tok", exp)
                .expect("reg cred");
            let m = model.get_mut(s_id).expect("model");
            m.cred_revoked = false;
            m.cred_expires_at = exp;
        }
        2 => {
            let m = model.get_mut(s_id).expect("model");
            if !m.configured {
                return;
            }
            let specs: Vec<McpToolSpec> = TOOLS
                .iter()
                .map(|t| McpToolSpec {
                    name: (*t).to_owned(),
                    title: None,
                    description: String::new(),
                    input_schema: json!({ "type": "object" }),
                    output_schema: None,
                })
                .collect();
            mgr.seed_warm_tools(s_id, specs).expect("seed");
            m.seeded_tools = TOOLS.iter().map(|t| (*t).to_owned()).collect();
        }
        3 => {
            let m = model.get_mut(s_id).expect("model");
            if !m.configured {
                return;
            }
            let disable = !m.disabled_tools.contains(t_name);
            mgr.set_tool_disabled(s_id, t_name, disable).expect("toggle disable");
            if disable {
                m.disabled_tools.insert(t_name.to_owned());
            } else {
                m.disabled_tools.remove(t_name);
            }
        }
        4 => {
            let _ = mgr.revoke_credential(&cred_id).await.expect("revoke");
            let m = model.get_mut(s_id).expect("model");
            m.cred_revoked = true;
            m.seeded_tools.clear();
        }
        5 => {
            let _ = mgr.remove_configured_thing(s_id).await.expect("remove");
            let m = model.get_mut(s_id).expect("model");
            m.configured = false;
            m.seeded_tools.clear();
            m.disabled_tools.clear();
        }
        6 => {
            *now_ms += 250;
        }
        _ => {
            let m = model.get(s_id).expect("model");
            let must_fail = !m.configured
                || !m.trusted
                || m.cred_revoked
                || m.cred_expires_at.is_none_or(|e| *now_ms >= e)
                || m.disabled_tools.contains(t_name)
                || !m.seeded_tools.contains(t_name);
            if !must_fail {
                return;
            }
            let canonical = format!("mcp__{}__{}", s_id.replace('-', "_"), t_name);
            let err = mgr
                .call_tool(
                    McpToolCallRequest {
                        tool_name: canonical,
                        arguments: json!({}),
                        timeout_ms: Some(25),
                        expected_epoch: None,
                    },
                    *now_ms,
                )
                .await
                .expect_err("unauthorized/disabled/removed tool must fail closed");
            assert!(
                !matches!(err, McpError::Timeout { .. }),
                "pre-IO denial must not hang: {err:?}"
            );
        }
    }
}

fn assert_warm_invariants(mgr: &McpManager, model: &BTreeMap<String, ModelServer>, now_ms: u64) {
    for tool in mgr.discover_tools_warm(now_ms) {
        let m = model.get(&tool.server_id).expect("known server");
        assert!(
            m.configured,
            "InvRemovedConfigRemovesTools violated for {}",
            tool.server_id
        );
        assert!(m.trusted, "untrusted server leaked tools");
        assert!(
            !m.cred_revoked,
            "InvRevokedCredentialDenied violated for {}",
            tool.server_id
        );
        assert!(
            m.cred_expires_at.is_some_and(|e| now_ms < e),
            "expired credential leaked tools for {}",
            tool.server_id
        );
        assert!(
            !m.disabled_tools.contains(&tool.raw_tool_name),
            "InvDisabledToolNeverCalled violated for {}:{}",
            tool.server_id,
            tool.raw_tool_name
        );
    }
}

fn fuzz_temp_dir() -> TempDir {
    let base = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&base).expect("mkdir target tmp");
    TempDir::new_in(&base).expect("tempdir")
}

#[tokio::test]
async fn mcp_servers_stateful_fuzzer_64_seeds_16k_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 260;

    let mut total_ops = 0usize;
    let td = fuzz_temp_dir();

    for seed in 0..SEEDS {
        let mut rng = XorShift64(0x9e37_79b9_7f4a_7c15 ^ (seed.wrapping_add(1).wrapping_mul(0xbf58_476d_1ce4_e5b9)));
        let backend = Arc::new(FileVaultBackend::new(td.path().join(format!("vault-{seed}"))));
        let vault_thing = ThingId::try_from("thing_mcp_fuzz_vault").expect("thing id");
        let vault = Arc::new(SecretVault::open_in_memory(backend, &vault_thing).expect("vault"));
        let mgr = McpManager::new(vault);
        let cred_thing = ThingId::try_from("thing_mcp_fuzz_cred").expect("cred thing");

        let mut model: BTreeMap<String, ModelServer> = SERVERS
            .iter()
            .map(|s| ((*s).to_owned(), ModelServer::default()))
            .collect();
        let mut now_ms: u64 = 1_000;

        for _ in 0..OPS_PER_SEED {
            total_ops += 1;
            apply_fuzz_op(&mgr, &mut model, &cred_thing, &mut rng, &mut now_ms).await;
            assert_warm_invariants(&mgr, &model, now_ms);
        }
    }

    assert!(total_ops >= 16_000, "fuzzer must run >= 16,000 ops (ran {total_ops})");
    println!("[fuzzer] mcp_servers_stateful_fuzzer passed: {SEEDS} seeds, {total_ops} ops, 0 invariant violations");
}
