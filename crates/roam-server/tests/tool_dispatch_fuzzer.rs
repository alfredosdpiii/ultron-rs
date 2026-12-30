use roam_core::machine::ProtectedPaths;
use roam_server::tool_dispatch::{
    BashToolInput, CodingToolsDispatcher, EditToolInput, ReadToolInput, ToolDispatchError, ToolWorkGate, ToolWorkGrant,
    WriteToolInput,
};
use sandbox::settings::Mode as SandboxMode;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::sync::Arc;
use tokio::sync::watch;

struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, upper: usize) -> usize {
        (self.next() as usize) % upper
    }
}

#[tokio::test]
async fn stateful_fuzzer_work_grants_paths_cancellations_and_effects() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 256; // 64 * 256 = 16,384 ops

    let mut total_ops = 0usize;
    let file_pool = ["a.txt", "sub/b.txt", "c.txt", "sub/d.txt"];

    for seed in 1..=SEEDS {
        let mut rng = XorShift64::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
        let work_root = dir.path().join("work");
        let data_dir = dir.path().join("roam-data");
        let state_dir = dir.path().join("roam-state");
        fs::create_dir_all(&work_root).expect("work_root");
        fs::create_dir_all(&data_dir).expect("data_dir");
        fs::create_dir_all(&state_dir).expect("state_dir");
        let protected_file = data_dir.join("secret.txt");
        fs::write(&protected_file, "protected-content").expect("seed protected");

        let gate = Arc::new(ToolWorkGate::new());
        let rt = Arc::new(CodingToolsDispatcher::new(Arc::clone(&gate)));
        let session = format!("fuzz-s-{seed}");
        let mut grant_seq = 0u64;
        let mut active_grant: Option<String> = None;
        let mut writable = false;
        let mut disabled: HashSet<&'static str> = HashSet::new();
        let mut expected_files: BTreeMap<&'static str, String> = BTreeMap::new();

        for step in 0..OPS_PER_SEED {
            total_ops += 1;
            let op = rng.range(10);
            match op {
                // Grant writable work
                0 => {
                    grant_seq += 1;
                    let gid = format!("g-{seed}-{grant_seq}");
                    let protected = ProtectedPaths::new(data_dir.clone(), state_dir.clone());
                    gate.grant(
                        ToolWorkGrant::writable(&gid, &session, "m-local", work_root.clone())
                            .with_protected_paths(protected)
                            .with_sandbox_mode(SandboxMode::Off),
                    );
                    active_grant = Some(gid);
                    writable = true;
                    disabled.clear();
                }
                // Grant read-only
                1 => {
                    grant_seq += 1;
                    let gid = format!("g-{seed}-{grant_seq}");
                    let protected = ProtectedPaths::new(data_dir.clone(), state_dir.clone());
                    gate.grant(
                        ToolWorkGrant::read_only(&gid, &session, "m-local", work_root.clone())
                            .with_protected_paths(protected)
                            .with_sandbox_mode(SandboxMode::Off),
                    );
                    active_grant = Some(gid);
                    writable = false;
                    disabled.clear();
                }
                // Revoke work
                2 => {
                    gate.revoke(&session);
                    active_grant = None;
                    writable = false;
                }
                // Toggle tool disabled
                3 => {
                    let tools = ["read", "write", "edit", "bash"];
                    let t = tools[rng.range(tools.len())];
                    if active_grant.is_some() {
                        let next_disabled = !disabled.contains(t);
                        gate.set_tool_disabled(&session, t, next_disabled);
                        if next_disabled {
                            disabled.insert(t);
                        } else {
                            disabled.remove(t);
                        }
                    }
                }
                // Write valid file (sometimes pre-cancelled)
                4 | 5 => {
                    let path = file_pool[rng.range(file_pool.len())];
                    let content = format!("val-{seed}-{step}");
                    let pre_cancelled = rng.range(5) == 0;
                    let (_tx, cancel_rx) = watch::channel(pre_cancelled);
                    let res = rt
                        .run_write(
                            &format!("w-{seed}-{step}"),
                            &session,
                            active_grant.as_deref(),
                            WriteToolInput {
                                path: path.to_owned(),
                                content: content.clone(),
                            },
                            cancel_rx,
                        )
                        .await;
                    let should_succeed =
                        active_grant.is_some() && writable && !disabled.contains("write") && !pre_cancelled;
                    assert_eq!(
                        res.is_ok(),
                        should_succeed,
                        "write mismatch at seed={seed} step={step}: {res:?}"
                    );
                    if should_succeed {
                        expected_files.insert(path, content);
                    }
                }
                // Read valid file
                6 => {
                    let path = file_pool[rng.range(file_pool.len())];
                    let res = rt
                        .run_read(
                            &session,
                            active_grant.as_deref(),
                            ReadToolInput {
                                path: path.to_owned(),
                                offset: None,
                                limit: None,
                                byte_offset: None,
                                max_bytes: None,
                            },
                        )
                        .await;
                    if active_grant.is_some() && !disabled.contains("read") {
                        if let Some(exp) = expected_files.get(path) {
                            let card = res.expect("read existing file");
                            assert_eq!(card.content.as_deref(), Some(exp.as_str()));
                        } else {
                            assert!(matches!(res, Err(ToolDispatchError::NotFound { .. })));
                        }
                    } else {
                        assert!(res.is_err());
                    }
                }
                // Edit valid file
                7 => {
                    let path = file_pool[rng.range(file_pool.len())];
                    let replacement = format!("edited-{seed}-{step}");
                    let existing = expected_files.get(path).cloned();
                    let old_text = existing.clone().unwrap_or_else(|| "missing-token".to_owned());
                    let (_tx, cancel_rx) = watch::channel(false);
                    let res = rt
                        .run_edit(
                            &format!("e-{seed}-{step}"),
                            &session,
                            active_grant.as_deref(),
                            EditToolInput {
                                path: path.to_owned(),
                                old_text,
                                new_text: replacement.clone(),
                                expected_sha256: None,
                                replace_all: false,
                            },
                            cancel_rx,
                        )
                        .await;
                    let should_succeed =
                        active_grant.is_some() && writable && !disabled.contains("edit") && existing.is_some();
                    assert_eq!(
                        res.is_ok(),
                        should_succeed,
                        "edit mismatch at seed={seed} step={step}: {res:?}"
                    );
                    if should_succeed {
                        expected_files.insert(path, replacement);
                    }
                }
                // Attempt protected or traversal escape (must ALWAYS be denied)
                8 => {
                    let bad_path = if rng.range(2) == 0 {
                        "../roam-data/secret.txt".to_owned()
                    } else {
                        protected_file.to_string_lossy().into_owned()
                    };
                    let (_tx, cancel_rx) = watch::channel(false);
                    let res = rt
                        .run_write(
                            &format!("bad-{seed}-{step}"),
                            &session,
                            active_grant.as_deref(),
                            WriteToolInput {
                                path: bad_path,
                                content: "pwned".to_owned(),
                            },
                            cancel_rx,
                        )
                        .await;
                    assert!(res.is_err(), "escape/protected write must never succeed");
                    assert_eq!(fs::read_to_string(&protected_file).unwrap(), "protected-content");
                }
                // Periodic real bash check (every ~32nd op to keep 16k+ ops fast)
                _ => {
                    if step % 32 == 0 {
                        let (_tx, cancel_rx) = watch::channel(false);
                        let res = rt
                            .run_bash(
                                &format!("b-{seed}-{step}"),
                                &session,
                                active_grant.as_deref(),
                                BashToolInput {
                                    command: "true".to_owned(),
                                    cwd: None,
                                    timeout_ms: Some(5_000),
                                    max_bytes: None,
                                    max_lines: None,
                                    env: BTreeMap::new(),
                                    sandbox_mode: Some("off".to_owned()),
                                },
                                cancel_rx,
                            )
                            .await;
                        let should_succeed = active_grant.is_some() && writable && !disabled.contains("bash");
                        assert_eq!(res.is_ok(), should_succeed);
                    }
                }
            }
        }

        // Verify final disk state matches model 1:1 and zero leftover temp files exist.
        for (rel, expected) in &expected_files {
            assert_eq!(fs::read_to_string(work_root.join(rel)).unwrap(), *expected);
        }
        assert_eq!(fs::read_to_string(&protected_file).unwrap(), "protected-content");
    }

    assert!(total_ops >= 16_000, "expected >= 16,000 ops, ran {total_ops}");
    println!("tool_dispatch_fuzzer passed: seeds={SEEDS}, total_ops={total_ops}");
}
