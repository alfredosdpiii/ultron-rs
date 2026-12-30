use roam_server::js::{
    BridgeTxId, BridgeTxState, BridgeTxTable, GuestFrame, RefusalCode, ThirdPartyNodeHost, decode_ndjson_frame,
    encode_ndjson_frame,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use tempfile::TempDir;

fn make_tempdir() -> TempDir {
    for var in ["TMPDIR", "XDG_RUNTIME_DIR"] {
        if let Some(val) = std::env::var_os(var) {
            let p = std::path::PathBuf::from(val);
            if p.is_dir() {
                return TempDir::new_in(p).expect("tempdir");
            }
        }
    }
    TempDir::new_in("/var/tmp").expect("tempdir")
}

fn write_file(dir: &Path, rel: &str, content: &str) {
    std::fs::write(dir.join(rel), content).expect("write fixture file");
}

fn write_plugin_fixture(dir: &Path, name: &str, pkg_prefix: &str) {
    write_file(
        dir,
        "plugin.json",
        &serde_json::to_string_pretty(&json!({
            "name": name,
            "version": "0.1.0",
            "title": "Fixture Plugin",
            "description": "Unmodified third-party v1 fixture",
            "icon": null,
            "requires": [],
            "default": "on",
            "facets": ["server", "worker", "web"]
        }))
        .expect("manifest json"),
    );

    write_file(
        dir,
        "package.json",
        &serde_json::to_string_pretty(&json!({
            "name": name.replace('.', "-"),
            "version": "0.1.0",
            "private": true,
            "type": "module",
            "exports": {
                ".": "./plugin.mjs",
                "./server": "./server.mjs",
                "./worker": "./worker.mjs",
                "./web": "./web.mjs"
            },
            "peerDependencies": {
                "@earendil-works/pi-roam": "=1.0.2",
                "react": "=19.1.0",
                "react-dom": "=19.1.0"
            },
            "dependencies": {}
        }))
        .expect("package json"),
    );

    write_file(
        dir,
        "plugin.mjs",
        &format!(
            "import {{ SUBPATH }} from \"{pkg_prefix}/v1\";\n\
             import {{ registerServer }} from \"./server.mjs\";\n\
             import {{ registerWorker }} from \"./worker.mjs\";\n\
             export const sdkSubpath = SUBPATH;\n\
             export function register(api) {{\n\
               registerServer(api);\n\
               registerWorker(api);\n\
             }}\n"
        ),
    );

    write_file(
        dir,
        "server.mjs",
        &format!(
            "import {{ SUBPATH }} from \"{pkg_prefix}/v1/server\";\n\
             export const serverSubpath = SUBPATH;\n\
             export function registerServer(api) {{\n\
               api.registerAction(\"increment\", async (payload, ctx) => {{\n\
                 const delta = typeof payload?.delta === \"number\" ? payload.delta : 1;\n\
                 const prev = Number((await ctx.read(\"count\")) ?? 0);\n\
                 const next = prev + delta;\n\
                 await ctx.call(\"set\", {{ key: \"count\", value: next }});\n\
                 const summary = await ctx.invokeOffer(\"summarize\", {{ count: next }});\n\
                 return {{ count: next, summary, subpath: serverSubpath }};\n\
               }});\n\
             }}\n"
        ),
    );

    write_file(
        dir,
        "worker.mjs",
        &format!(
            "import {{ SUBPATH }} from \"{pkg_prefix}/v1/worker\";\n\
             export const workerSubpath = SUBPATH;\n\
             export function registerWorker(api) {{\n\
               api.registerOffer(\"summarize\", async (payload) => {{\n\
                 const count = typeof payload?.count === \"number\" ? payload.count : 0;\n\
                 return {{ label: `count=${{count}}`, count, subpath: workerSubpath }};\n\
               }});\n\
             }}\n"
        ),
    );

    write_file(
        dir,
        "web.mjs",
        &format!(
            "import {{ SUBPATH }} from \"{pkg_prefix}/v1/web\";\n\
             export const webSubpath = SUBPATH;\n\
             export function renderView(state, revision) {{\n\
               return `<p data-rev=\"${{revision}}\">${{state.count ?? 0}}</p>`;\n\
             }}\n"
        ),
    );
}

#[tokio::test]
async fn third_party_node_host_runs_both_dual_package_names_and_enforces_refusals() {
    let host = ThirdPartyNodeHost::discover().expect("discover guest-host.mjs");
    assert_eq!(host.spawn_count(), 0, "no Node process spawned before third-party load");

    let bad_ns = make_tempdir();
    write_plugin_fixture(bad_ns.path(), "pi.forbidden", "@earendil-works/pi-roam");
    let err = host
        .load_plugin_dir(bad_ns.path())
        .await
        .expect_err("pi.* must be refused");
    assert_eq!(err.code, RefusalCode::ReservedNamespace);
    assert_eq!(host.spawn_count(), 0, "reserved namespace must not spawn Node");

    let dir_a = make_tempdir();
    write_plugin_fixture(dir_a.path(), "acme.alpha", "@earendil-works/pi-roam");
    let loaded_a = host.load_plugin_dir(dir_a.path()).await.expect("load acme.alpha");
    assert_eq!(loaded_a.plugin_id, "acme.alpha");
    assert!(loaded_a.actions.contains(&"increment".to_owned()));
    assert!(loaded_a.offers.contains(&"summarize".to_owned()));
    assert!(loaded_a.has_web);
    assert_eq!(host.spawn_count(), 1);

    let act1 = host
        .invoke_action("acme.alpha", "increment", json!({ "delta": 3 }))
        .await
        .expect("invoke increment");
    assert_eq!(act1.revision, 1);
    assert_eq!(act1.result["count"], json!(3));
    assert_eq!(act1.result["summary"]["label"], json!("count=3"));
    assert_eq!(act1.state.get("count"), Some(&json!(3)));

    let offer1 = host
        .invoke_offer("acme.alpha", "summarize", json!({ "count": 3 }))
        .await
        .expect("invoke summarize");
    assert_eq!(offer1.revision, 1);
    assert_eq!(offer1.result["label"], json!("count=3"));

    let dir_b = make_tempdir();
    write_plugin_fixture(dir_b.path(), "acme.beta", "@ultron/roam");
    let loaded_b = host.load_plugin_dir(dir_b.path()).await.expect("load acme.beta");
    assert_eq!(loaded_b.plugin_id, "acme.beta");
    let act_b = host
        .invoke_action("acme.beta", "increment", json!({ "delta": 5 }))
        .await
        .expect("invoke beta increment");
    assert_eq!(act_b.revision, 1);
    assert_eq!(act_b.result["count"], json!(5));

    let negative_cases = [
        (
            "acme.async",
            "export async function register(api) { api.registerAction('x', () => 1); }\n",
            RefusalCode::RegistrationOrder,
        ),
        (
            "acme.badmod",
            "import '@earendil-works/pi-roam/internal';\nexport function register() {}\n",
            RefusalCode::UnsupportedModule,
        ),
    ];
    for (name, override_src, expected_code) in negative_cases {
        let dir = make_tempdir();
        write_plugin_fixture(dir.path(), name, "@earendil-works/pi-roam");
        write_file(dir.path(), "plugin.mjs", override_src);
        let err = host
            .load_plugin_dir(dir.path())
            .await
            .expect_err("invalid plugin must fail");
        assert_eq!(err.code, expected_code);
    }

    host.dispose_plugin("acme.alpha").await.expect("dispose alpha");
    let post_dispose = host
        .invoke_action("acme.alpha", "increment", json!({ "delta": 1 }))
        .await
        .expect_err("disposed plugin must refuse action");
    assert_eq!(post_dispose.code, RefusalCode::Disposed);

    host.dispose_all().await;
}

#[tokio::test]
async fn third_party_ipc_benchmark_2000_ops_under_10ms_p95() {
    let host = ThirdPartyNodeHost::discover().expect("discover guest-host.mjs");
    let dir = make_tempdir();
    write_plugin_fixture(dir.path(), "acme.bench", "@earendil-works/pi-roam");
    host.load_plugin_dir(dir.path()).await.expect("load bench plugin");

    let report = host
        .run_ipc_benchmark("acme.bench", 2_000)
        .await
        .expect("run 2000-op IPC bench");
    println!(
        "PR17_IPC_BENCH_JSON={}",
        serde_json::to_string(&report).expect("serialize bench report")
    );
    assert_eq!(report.iterations, 2_000);
    assert!(
        report.p95_ms <= 10.0,
        "IPC benchmark p95_ms={:.4} exceeded 10.0 ms cap",
        report.p95_ms
    );

    host.dispose_all().await;
}

struct XorShift64(u64);
impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

struct FuzzEnv {
    table: BridgeTxTable,
    known_txs: Vec<(BridgeTxId, u64)>,
    cancelled_txs: BTreeSet<BridgeTxId>,
}

impl FuzzEnv {
    fn pick_tx(&self, rng: &mut XorShift64) -> Option<(BridgeTxId, u64)> {
        if self.known_txs.is_empty() {
            return None;
        }
        Some(self.known_txs[(rng.next() as usize) % self.known_txs.len()])
    }

    fn step(&mut self, rng: &mut XorShift64, op_idx: usize) {
        let was_disposed = self.table.is_disposed();
        let rev_before = self.table.revision();
        let active_gen = self.table.active_generation();
        match rng.next() % 11 {
            0..=1 => {
                let g = if (rng.next() & 3) == 0 && active_gen > 1 {
                    active_gen - 1
                } else {
                    active_gen
                };
                if let Ok(tx_id) = self.table.begin_tx(g) {
                    assert!(!was_disposed, "InvNoPostDisposalWrite: begin_tx after dispose");
                    assert_eq!(g, active_gen, "InvGenerationFenced: stale gen began tx");
                    self.known_txs.push((tx_id, g));
                }
            }
            2 => {
                if self.table.enter_callback().is_ok() {
                    assert!(!was_disposed);
                    let re = self.table.enter_callback().expect_err("reentrant must fail");
                    assert_eq!(re.code, RefusalCode::Reentrant);
                    self.table.leave_callback();
                }
            }
            3..=4 => {
                if let Some((tx_id, g)) = self.pick_tx(rng)
                    && self
                        .table
                        .stage_write(tx_id, g, format!("k{}", op_idx % 5), json!(op_idx))
                        .is_ok()
                {
                    assert!(!was_disposed, "InvNoPostDisposalWrite: write after dispose");
                    assert_eq!(g, active_gen, "InvGenerationFenced: stale write succeeded");
                    assert!(!self.cancelled_txs.contains(&tx_id), "InvCancelPreventsCommit");
                }
            }
            5 => {
                if let Some((tx_id, _)) = self.pick_tx(rng)
                    && self.table.tx_state(tx_id) == Some(BridgeTxState::Open)
                {
                    let _ = self.table.cancel_tx(tx_id);
                    self.cancelled_txs.insert(tx_id);
                }
            }
            6..=7 => {
                if let Some((tx_id, g)) = self.pick_tx(rng)
                    && self.table.commit_tx(tx_id, g).is_ok()
                {
                    assert!(!was_disposed, "InvNoPostDisposalWrite: commit after dispose");
                    assert_eq!(g, active_gen, "InvGenerationFenced: stale commit succeeded");
                    assert!(!self.cancelled_txs.contains(&tx_id), "InvCancelPreventsCommit");
                }
            }
            8 => {
                if let Some((tx_id, _)) = self.pick_tx(rng) {
                    let _ = self.table.abort_tx(tx_id);
                }
            }
            9 => {
                if (rng.next() % 12) == 0 {
                    let _ = self.table.rotate_generation();
                } else if (rng.next() % 30) == 0 {
                    self.table.dispose();
                }
            }
            _ => fuzz_frames(rng, op_idx),
        }

        assert!(self.table.open_count() <= self.table.max_open_tx(), "InvTxBounded");
        if was_disposed {
            assert_eq!(self.table.revision(), rev_before, "InvNoPostDisposalWrite");
        }
    }
}

fn fuzz_frames(rng: &mut XorShift64, op_idx: usize) {
    let bad_frames = [
        "",
        "{not-json",
        "{\"kind\":\"unknown\"}",
        "{\"kind\":\"guest_request\"}",
    ];
    let sample = bad_frames[(rng.next() as usize) % bad_frames.len()];
    let err = decode_ndjson_frame(sample).expect_err("malformed frame must fail");
    assert_eq!(err.code, RefusalCode::MalformedFrame);

    let valid = GuestFrame::GuestRequest {
        id: format!("id-{op_idx}"),
        method: "ping".to_owned(),
        params: Value::Null,
    };
    let wire = encode_ndjson_frame(&valid).expect("encode valid");
    assert_eq!(decode_ndjson_frame(&wire).expect("decode valid"), valid);
}

#[test]
fn stateful_property_fuzzer_64_seeds_16000_ops_holds_bridge_tla_invariants() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 250;
    let mut total_ops = 0_usize;

    for seed in 1..=SEEDS {
        let mut rng = XorShift64(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let max_open = ((rng.next() % 4) + 1) as usize;
        let mut env = FuzzEnv {
            table: BridgeTxTable::new(1, max_open),
            known_txs: Vec::new(),
            cancelled_txs: BTreeSet::new(),
        };
        for op_idx in 0..OPS_PER_SEED {
            total_ops += 1;
            env.step(&mut rng, op_idx);
        }
    }

    assert_eq!(total_ops, 16_000);
    println!("PR17_BRIDGE_FUZZER: seeds={SEEDS} ops={total_ops} violations=0");
}

#[test]
fn clean_room_bundle_discovers_web_dist_and_guest_host_relative_to_exe() {
    let tmp = make_tempdir();
    let prefix = tmp.path().join("prefix");
    let bin_dir = prefix.join("bin");
    let web_dist = prefix.join("share/ultron-roam/web-dist");
    let guest_host = prefix.join("share/ultron-roam/roam-sdk/src/node/guest-host.mjs");
    std::fs::create_dir_all(&bin_dir).expect("mkdir bin");
    std::fs::create_dir_all(&web_dist).expect("mkdir web-dist");
    std::fs::create_dir_all(guest_host.parent().expect("parent")).expect("mkdir sdk");
    std::fs::write(web_dist.join("index.html"), "<!doctype html>").expect("write index");
    std::fs::write(&guest_host, "// guest host").expect("write guest-host");

    let resolved_dist = roam_server::boot::resolve_web_dist_dir_from(None, Some(&bin_dir));
    assert_eq!(resolved_dist, Some(bin_dir.join("../share/ultron-roam/web-dist")));

    let empty_cwd = tmp.path().join("empty-cwd");
    std::fs::create_dir_all(&empty_cwd).expect("mkdir empty-cwd");
    let resolved_guest =
        roam_server::js::host::resolve_guest_host_script_from(None, Some(&bin_dir), Some(&empty_cwd), None)
            .expect("resolve installed guest-host.mjs");
    assert_eq!(
        resolved_guest,
        bin_dir.join("../share/ultron-roam/roam-sdk/src/node/guest-host.mjs")
    );

    let unpacked_dir = tmp.path().join("unpacked");
    let unpacked_web = unpacked_dir.join("share/ultron-roam/web-dist");
    let unpacked_guest = unpacked_dir.join("share/ultron-roam/roam-sdk/src/node/guest-host.mjs");
    std::fs::create_dir_all(&unpacked_web).expect("mkdir unpacked web");
    std::fs::create_dir_all(unpacked_guest.parent().expect("parent")).expect("mkdir unpacked sdk");
    std::fs::write(&unpacked_guest, "// unpacked guest").expect("write unpacked guest");

    assert_eq!(
        roam_server::boot::resolve_web_dist_dir_from(None, Some(&unpacked_dir)),
        Some(unpacked_web)
    );
    assert_eq!(
        roam_server::js::host::resolve_guest_host_script_from(None, Some(&unpacked_dir), Some(&empty_cwd), None,)
            .expect("resolve unpacked guest-host.mjs"),
        unpacked_guest
    );
}
