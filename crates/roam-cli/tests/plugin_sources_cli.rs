use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Instant;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_ultron-roam");

fn run_cli_bin(home: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .env("HOME", home)
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_RUNTIME_DIR", home.join("runtime"))
        .stdin(Stdio::null());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("spawn ultron-roam");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn write_plugin_folder(dir: &Path, name: &str, version: &str, always_on: bool) {
    fs::create_dir_all(dir).expect("mkdir plugin");
    let manifest = json!({
        "apiVersion": 1,
        "name": name,
        "version": version,
        "title": name,
        "description": "cli e2e plugin",
        "alwaysOn": always_on,
    });
    fs::write(dir.join("plugin.json"), manifest.to_string()).expect("write plugin.json");
    fs::write(
        dir.join("plugin.mjs"),
        "export function register(api) { return api; }\n",
    )
    .expect("write plugin.mjs");
    fs::write(
        dir.join("package.json"),
        json!({ "name": name, "version": version }).to_string(),
    )
    .expect("write package.json");
}

fn build_tgz(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = Vec::new();
    for (name, data) in files {
        let mut header = [0u8; 512];
        let nb = name.as_bytes();
        header[..nb.len()].copy_from_slice(nb);
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size_oct = format!("{:011o}\0", data.len());
        header[124..136].copy_from_slice(size_oct.as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let sum: u32 = header.iter().map(|b| u32::from(*b)).sum();
        let chk = format!("{sum:06o}\0 ");
        header[148..156].copy_from_slice(chk.as_bytes());

        tar.extend_from_slice(&header);
        tar.extend_from_slice(data);
        let rem = data.len() % 512;
        if rem != 0 {
            tar.extend(std::iter::repeat_n(0u8, 512 - rem));
        }
    }
    tar.extend(std::iter::repeat_n(0u8, 1024));
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&tar).expect("gz write");
    enc.finish().expect("gz finish")
}

struct SyncRegistry {
    latest: String,
    tarballs: BTreeMap<String, Vec<u8>>,
    down: bool,
}

fn spawn_sync_registry(state: Arc<RwLock<SyncRegistry>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind registry");
    let addr = listener.local_addr().expect("addr");
    let base = format!("http://{addr}");
    let base_thread = base.clone();

    thread::spawn(move || {
        for stream_res in listener.incoming() {
            let Ok(mut stream) = stream_res else { break };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            let (status, body) = {
                let g = state.read().expect("read reg");
                if g.down {
                    ("503 Service Unavailable", b"down".to_vec())
                } else if let Some(v) = path.strip_prefix("/tgz/").and_then(|s| s.strip_suffix(".tgz")) {
                    g.tarballs
                        .get(v)
                        .map_or(("404 Not Found", b"missing".to_vec()), |b| ("200 OK", b.clone()))
                } else {
                    let mut versions = serde_json::Map::new();
                    for v in g.tarballs.keys() {
                        versions.insert(
                            v.clone(),
                            json!({ "version": v, "dist": { "tarball": format!("{base_thread}/tgz/{v}.tgz") } }),
                        );
                    }
                    let meta = json!({
                        "name": "cli-npm-plugin",
                        "dist-tags": { "latest": g.latest },
                        "versions": versions,
                    });
                    ("200 OK", meta.to_string().into_bytes())
                }
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    base
}

fn init_git_plugin_repo(dir: &Path, name: &str) {
    write_plugin_folder(dir, name, "0.5.0", false);
    for args in [&["init", "-q"][..], &["add", "."], &["commit", "-q", "-m", "init"]] {
        let st = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "E2E")
            .env("GIT_AUTHOR_EMAIL", "e2e@example.com")
            .env("GIT_COMMITTER_NAME", "E2E")
            .env("GIT_COMMITTER_EMAIL", "e2e@example.com")
            .status()
            .expect("git");
        assert!(st.success(), "git {args:?} failed");
    }
}

#[test]
fn live_cli_e2e_sources_install_preview_retry_update_switches_and_remove() {
    let tmp = make_temp_dir();
    let home = tmp.path().join("home");
    let instance_dir = tmp.path().join("instance");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&instance_dir).expect("mkdir instance");
    fs::set_permissions(&instance_dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    let dir_arg = instance_dir.to_string_lossy().into_owned();

    // 1. Folder fixture (alwaysOn so we can test --only refusal).
    let folder_src = tmp.path().join("folder-core");
    write_plugin_folder(&folder_src, "acme.core", "1.0.0", true);
    let folder_str = folder_src.to_string_lossy().into_owned();

    // Non-interactive install without --yes must refuse and leave ledger untouched.
    let (code, stdout, _) = run_cli_bin(
        &home,
        &["plugin", "install", &folder_str, "--dir", &dir_arg, "--json"],
        &[],
    );
    assert_eq!(code, 1, "expected refusal without --yes: {stdout}");
    assert!(!instance_dir.join("sources/ledger.json").exists());

    // Pure preview leaves ledger untouched.
    let (code, stdout, _) = run_cli_bin(
        &home,
        &["plugin", "preview", &folder_str, "--dir", &dir_arg, "--json"],
        &[],
    );
    assert_eq!(code, 0, "preview failed: {stdout}");
    assert!(!instance_dir.join("sources/ledger.json").exists());

    // Install folder with --yes.
    let (code, stdout, _) = run_cli_bin(
        &home,
        &["plugin", "install", &folder_str, "--yes", "--dir", &dir_arg, "--json"],
        &[],
    );
    assert_eq!(code, 0, "folder install failed: {stdout}");

    // 2. Local npm: fixture (start down to test retry, then bring up, then advance version).
    let tgz_v1 = build_tgz(&[
        (
            "package/plugin.json",
            br#"{"apiVersion":1,"name":"acme.npm","version":"1.0.0","title":"NPM v1"}"#,
        ),
        ("package/plugin.mjs", b"export function register(api) { return api; }\n"),
    ]);
    let tgz_v2 = build_tgz(&[
        (
            "package/plugin.json",
            br#"{"apiVersion":1,"name":"acme.npm","version":"1.1.0","title":"NPM v2"}"#,
        ),
        ("package/plugin.mjs", b"export function register(api) { return api; }\n"),
    ]);
    let mut tarballs = BTreeMap::new();
    tarballs.insert("1.0.0".to_owned(), tgz_v1);
    let reg_state = Arc::new(RwLock::new(SyncRegistry {
        latest: "1.0.0".to_owned(),
        tarballs,
        down: true,
    }));
    let reg_url = spawn_sync_registry(Arc::clone(&reg_state));
    let reg_env = [("ULTRON_ROAM_NPM_REGISTRY", reg_url.as_str())];

    // Interrupted/failed install records failed entry; retry succeeds once registry recovers.
    let (code, _, _) = run_cli_bin(
        &home,
        &[
            "plugin",
            "install",
            "npm:cli-npm-plugin",
            "--yes",
            "--dir",
            &dir_arg,
            "--json",
        ],
        &reg_env,
    );
    assert_eq!(code, 1, "expected failed install while registry down");

    reg_state.write().expect("reg write").down = false;
    let (code, stdout, _) = run_cli_bin(
        &home,
        &["plugin", "retry", "npm:cli-npm-plugin", "--dir", &dir_arg, "--json"],
        &reg_env,
    );
    assert_eq!(code, 0, "retry failed: {stdout}");

    // Advance registry to 1.1.0, run check-updates and update.
    {
        let mut g = reg_state.write().expect("reg write");
        g.latest = "1.1.0".to_owned();
        g.tarballs.insert("1.1.0".to_owned(), tgz_v2);
    }
    let (code, stdout, _) = run_cli_bin(
        &home,
        &["plugin", "check-updates", "--dir", &dir_arg, "--json"],
        &reg_env,
    );
    assert_eq!(code, 0, "check-updates failed: {stdout}");
    let checks: Value = serde_json::from_str(&stdout).expect("json");
    assert!(
        checks
            .as_array()
            .expect("array")
            .iter()
            .any(|e| e["updateAvailable"] == true && e["latestVersion"] == "1.1.0"),
        "expected updateAvailable=true for 1.1.0: {stdout}"
    );

    let (code, stdout, _) = run_cli_bin(&home, &["plugin", "update", "--dir", &dir_arg, "--json"], &reg_env);
    assert_eq!(code, 0, "update failed: {stdout}");

    // 3. Local git: fixture.
    let git_dir = tmp.path().join("git-fixture");
    init_git_plugin_repo(&git_dir, "acme.git");
    let git_spec = format!("git:file://{}", git_dir.display());
    let (code, stdout, _) = run_cli_bin(
        &home,
        &["plugin", "install", &git_spec, "--yes", "--dir", &dir_arg, "--json"],
        &[],
    );
    assert_eq!(code, 0, "git install failed: {stdout}");

    // 4. Compare JSON list and sources.
    let (code_l, list_out, _) = run_cli_bin(&home, &["plugin", "list", "--dir", &dir_arg, "--json"], &[]);
    let (code_s, src_out, _) = run_cli_bin(&home, &["plugin", "sources", "--dir", &dir_arg, "--json"], &[]);
    assert_eq!(code_l, 0);
    assert_eq!(code_s, 0);
    let list_json: Value = serde_json::from_str(&list_out).expect("list json");
    let src_json: Value = serde_json::from_str(&src_out).expect("sources json");
    assert_eq!(src_json["sources"].as_array().expect("sources").len(), 3);
    assert_eq!(list_json["plugins"].as_array().expect("plugins").len(), 3);

    // 5. Exercise --only refusal (acme.core is alwaysOn).
    let (code_only, only_out, _) = run_cli_bin(
        &home,
        &["plugin", "on", "acme.npm", "--only", "--dir", &dir_arg, "--json"],
        &[],
    );
    assert_eq!(code_only, 1, "expected --only refusal: {only_out}");
    let (code_off, _, _) = run_cli_bin(&home, &["plugin", "off", "acme.core", "--dir", &dir_arg, "--json"], &[]);
    assert_eq!(code_off, 1, "expected alwaysOn off refusal");

    // 6. Connect `plugin new --install --yes`.
    let new_dir = tmp.path().join("scaffolded-plugin");
    let new_str = new_dir.to_string_lossy().into_owned();
    let (code_new, new_out, _) = run_cli_bin(
        &home,
        &[
            "plugin",
            "new",
            &new_str,
            "--name",
            "acme.scaffold",
            "--install",
            "--yes",
            "--instance-dir",
            &dir_arg,
            "--json",
        ],
        &[],
    );
    assert_eq!(code_new, 0, "plugin new --install failed: {new_out}");

    // 7. Remove folder source and assert user checkout still exists untouched!
    let (code_rm, rm_out, _) = run_cli_bin(
        &home,
        &["plugin", "remove", &folder_str, "--dir", &dir_arg, "--json"],
        &[],
    );
    assert_eq!(code_rm, 0, "remove failed: {rm_out}");
    assert!(
        folder_src.join("plugin.json").is_file(),
        "user checkout must remain untouched"
    );
}

#[test]
fn offline_scan_benchmark_100_sources_p95_under_500ms() {
    let tmp = make_temp_dir();
    let home = tmp.path().join("home");
    let instance_dir = tmp.path().join("bench-instance");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&instance_dir).expect("mkdir instance");
    fs::set_permissions(&instance_dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");

    // Seed 100 installed sources directly via SourceManager (offline).
    let rt = tokio::runtime::Runtime::new().expect("rt");
    let mgr = roam_server::sources::SourceManager::new(
        &instance_dir,
        roam_core::source::DevicePluginPolicy::default_with_base(),
    );
    rt.block_on(async {
        for i in 0..100usize {
            let src = tmp.path().join(format!("p-{i:03}"));
            write_plugin_folder(&src, &format!("bench.p{i:03}"), "1.0.0", false);
            mgr.install(&src.to_string_lossy(), tmp.path())
                .await
                .expect("seed install");
        }
    });

    let dir_arg = instance_dir.to_string_lossy().into_owned();
    // 2 warmup runs
    for _ in 0..2 {
        let (code, _, _) = run_cli_bin(&home, &["plugin", "list", "--dir", &dir_arg, "--json"], &[]);
        assert_eq!(code, 0);
    }

    const RUNS: usize = 12;
    let mut list_ms = Vec::with_capacity(RUNS);
    let mut sources_ms = Vec::with_capacity(RUNS);

    for _ in 0..RUNS {
        let t0 = Instant::now();
        let (code, out, _) = run_cli_bin(&home, &["plugin", "list", "--dir", &dir_arg, "--json"], &[]);
        let dt = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(code, 0);
        let parsed: Value = serde_json::from_str(&out).expect("list json");
        assert_eq!(parsed["plugins"].as_array().expect("plugins").len(), 100);
        list_ms.push(dt);

        let t1 = Instant::now();
        let (code2, out2, _) = run_cli_bin(&home, &["plugin", "sources", "--dir", &dir_arg, "--json"], &[]);
        let dt2 = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(code2, 0);
        let parsed2: Value = serde_json::from_str(&out2).expect("sources json");
        assert_eq!(parsed2["sources"].as_array().expect("sources").len(), 100);
        sources_ms.push(dt2);
    }

    list_ms.sort_by(f64::total_cmp);
    sources_ms.sort_by(f64::total_cmp);
    let p95_idx = ((RUNS as f64) * 0.95).ceil() as usize - 1;
    let list_p95 = list_ms[p95_idx];
    let sources_p95 = sources_ms[p95_idx];

    eprintln!(
        "{}",
        json!({
            "benchmark": "offline_scan_100_sources_cli",
            "sources": 100,
            "runs": RUNS,
            "capMs": 500.0,
            "pluginList": {
                "minMs": list_ms[0],
                "p50Ms": list_ms[RUNS / 2],
                "p95Ms": list_p95,
                "maxMs": list_ms[RUNS - 1],
            },
            "pluginSources": {
                "minMs": sources_ms[0],
                "p50Ms": sources_ms[RUNS / 2],
                "p95Ms": sources_p95,
                "maxMs": sources_ms[RUNS - 1],
            }
        })
    );

    assert!(
        list_p95 <= 500.0,
        "plugin list p95 {list_p95:.2} ms exceeded 500.0 ms cap"
    );
    assert!(
        sources_p95 <= 500.0,
        "plugin sources p95 {sources_p95:.2} ms exceeded 500.0 ms cap"
    );
}

fn make_temp_dir() -> TempDir {
    let base = std::env::var_os("TMPDIR")
        .filter(|v| !v.is_empty())
        .map_or_else(|| std::path::PathBuf::from("/var/tmp"), std::path::PathBuf::from);
    TempDir::new_in(base).expect("tempdir")
}
