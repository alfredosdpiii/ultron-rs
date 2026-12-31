use kernel::{HostHandler, Signal};
use kernel_apis::scoped_host::ScopeIdentity;
use roam_core::machine::ProtectedPaths;
use roam_data::link::WsConfig;
use roam_data::reactor::{ChordReactor, ReactorConfig};
use roam_server::http::HttpRouter;
use roam_server::identity::{IdentityStore, PersonRole, wall_now_ms};
use roam_server::origin::{HostPolicy, SharedHostPolicy, SignInLinks};
use roam_server::rlm::handler::{RoamRlmHandlerDeps, RoamRlmInnerHandler};
use roam_server::things_admin::ShareRole;
use roam_server::tool_dispatch::{
    BashToolInput, CODING_TOOL_NAMES, CodingToolLimits, CodingToolsDispatcher, EditToolInput, ReadToolInput,
    TOOLS_BASH_PATH, TOOLS_CANCEL_PATH, TOOLS_DECLARATIONS_PATH, TOOLS_EDIT_PATH, TOOLS_READ_PATH, TOOLS_WRITE_PATH,
    ToolDispatchError, ToolWorkGate, ToolWorkGrant, WriteToolInput, build_filtered_env,
    coding_tool_codemode_declarations, coding_tool_definitions, mount_coding_tool_routes, register_coding_tools,
};
use roam_server::turn::{
    DefaultToolAuthorizer, EpochFence, RoamSessionStorage, SessionAccessContext, ThingToolRegistry, ToolCallOutcome,
    ToolCallRequest, ToolDispatcher,
};
use sandbox::settings::Mode as SandboxMode;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

fn make_work_fixture(
    session_id: &str,
    grant_id: &str,
) -> (tempfile::TempDir, Arc<ToolWorkGate>, Arc<CodingToolsDispatcher>) {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let work_root = dir.path().join("work");
    let data_dir = dir.path().join("roam-data");
    let state_dir = dir.path().join("roam-state");
    fs::create_dir_all(&work_root).expect("create work_root");
    fs::create_dir_all(&data_dir).expect("create data_dir");
    fs::create_dir_all(&state_dir).expect("create state_dir");

    let gate = Arc::new(ToolWorkGate::new());
    let protected = ProtectedPaths::new(data_dir, state_dir);
    gate.grant(
        ToolWorkGrant::writable(grant_id, session_id, "machine-local", work_root)
            .with_protected_paths(protected)
            .with_sandbox_mode(SandboxMode::Off),
    );
    let dispatcher = Arc::new(CodingToolsDispatcher::new(Arc::clone(&gate)));
    (dir, gate, dispatcher)
}

fn no_cancel() -> watch::Receiver<bool> {
    let (_tx, rx) = watch::channel(false);
    rx
}

#[tokio::test]
async fn exact_patch_matching_and_stale_edit_rejection() {
    let (dir, _gate, rt) = make_work_fixture("sess-edit", "grant-edit");
    let work_root = dir.path().join("work");

    let write_card = rt
        .run_write(
            "c1",
            "sess-edit",
            Some("grant-edit"),
            WriteToolInput {
                path: "notes.txt".to_owned(),
                content: "alpha\nbeta\nalpha\n".to_owned(),
            },
            no_cancel(),
        )
        .await
        .expect("initial write");
    assert!(write_card.created);

    // Ambiguous match without replaceAll is rejected and bytes stay untouched.
    let ambig = rt
        .run_edit(
            "c2",
            "sess-edit",
            Some("grant-edit"),
            EditToolInput {
                path: "notes.txt".to_owned(),
                old_text: "alpha".to_owned(),
                new_text: "ALPHA".to_owned(),
                expected_sha256: None,
                replace_all: false,
            },
            no_cancel(),
        )
        .await
        .expect_err("ambiguous edit must fail");
    assert!(matches!(ambig, ToolDispatchError::PatchMismatch { occurrences: 2, .. }));
    assert_eq!(
        fs::read_to_string(work_root.join("notes.txt")).unwrap(),
        "alpha\nbeta\nalpha\n"
    );

    // Exact unique match succeeds and emits structured diff card.
    let diff_card = rt
        .run_edit(
            "c3",
            "sess-edit",
            Some("grant-edit"),
            EditToolInput {
                path: "notes.txt".to_owned(),
                old_text: "beta".to_owned(),
                new_text: "BETA_2".to_owned(),
                expected_sha256: Some(write_card.sha256.clone()),
                replace_all: false,
            },
            no_cancel(),
        )
        .await
        .expect("exact edit must succeed");
    assert_eq!(diff_card.replacements, 1);
    assert_eq!(diff_card.additions, 1);
    assert_eq!(diff_card.deletions, 1);
    assert!(diff_card.diff.contains("-beta\n+BETA_2\n"));
    assert_ne!(diff_card.before_sha256, diff_card.after_sha256);

    // Stale expectedSha256 is rejected with StaleEdit conflict and bytes stay untouched.
    let stale = rt
        .run_edit(
            "c4",
            "sess-edit",
            Some("grant-edit"),
            EditToolInput {
                path: "notes.txt".to_owned(),
                old_text: "BETA_2".to_owned(),
                new_text: "BETA_3".to_owned(),
                expected_sha256: Some(write_card.sha256),
                replace_all: false,
            },
            no_cancel(),
        )
        .await
        .expect_err("stale edit must fail");
    assert!(matches!(stale, ToolDispatchError::StaleEdit { .. }));
    assert_eq!(
        fs::read_to_string(work_root.join("notes.txt")).unwrap(),
        "alpha\nBETA_2\nalpha\n"
    );

    // replaceAll replaces both occurrences.
    let all_card = rt
        .run_edit(
            "c5",
            "sess-edit",
            Some("grant-edit"),
            EditToolInput {
                path: "notes.txt".to_owned(),
                old_text: "alpha".to_owned(),
                new_text: "omega".to_owned(),
                expected_sha256: Some(diff_card.after_sha256),
                replace_all: true,
            },
            no_cancel(),
        )
        .await
        .expect("replaceAll must succeed");
    assert_eq!(all_card.replacements, 2);
    assert_eq!(
        fs::read_to_string(work_root.join("notes.txt")).unwrap(),
        "omega\nBETA_2\nomega\n"
    );
}

#[tokio::test]
async fn read_binary_detection_and_multibyte_utf8_offsets() {
    let (dir, _gate, rt) = make_work_fixture("sess-read", "grant-read");
    let work_root = dir.path().join("work");

    // Binary file with NUL bytes.
    fs::write(
        work_root.join("blob.bin"),
        [0x89, b'P', b'N', b'G', 0x00, 0x01, 0x02, 0x03],
    )
    .expect("write bin");
    let bin_card = rt
        .run_read(
            "sess-read",
            Some("grant-read"),
            ReadToolInput {
                path: "blob.bin".to_owned(),
                offset: None,
                limit: None,
                byte_offset: None,
                max_bytes: None,
            },
        )
        .await
        .expect("read binary");
    assert!(bin_card.is_binary);
    assert!(bin_card.content.is_none());
    assert_eq!(bin_card.total_bytes, 8);

    // Editing binary file must be rejected.
    let bin_edit = rt
        .run_edit(
            "c-bin",
            "sess-read",
            Some("grant-read"),
            EditToolInput {
                path: "blob.bin".to_owned(),
                old_text: "PNG".to_owned(),
                new_text: "JPG".to_owned(),
                expected_sha256: None,
                replace_all: false,
            },
            no_cancel(),
        )
        .await
        .expect_err("editing binary must fail");
    assert!(matches!(bin_edit, ToolDispatchError::BinaryFile { .. }));

    // Multibyte UTF-8 text: 4-byte emoji + 3-byte CJK + 2-byte accented.
    let utf8_text = "🚀日本語é\nline2-🚀\nline3-end\n";
    fs::write(work_root.join("utf8.txt"), utf8_text).expect("write utf8");

    // byteOffset=2 lands inside the 4-byte 🚀; maxBytes=5 lands inside CJK; must never panic or split UTF-8.
    let slice_card = rt
        .run_read(
            "sess-read",
            Some("grant-read"),
            ReadToolInput {
                path: "utf8.txt".to_owned(),
                offset: None,
                limit: None,
                byte_offset: Some(2),
                max_bytes: Some(5),
            },
        )
        .await
        .expect("read multibyte offset");
    assert!(!slice_card.is_binary);
    assert_eq!(slice_card.byte_offset, 4);
    assert_eq!(slice_card.content.as_deref(), Some("日"));
    assert!(slice_card.truncated);

    // Line-based pagination.
    let line_card = rt
        .run_read(
            "sess-read",
            Some("grant-read"),
            ReadToolInput {
                path: "utf8.txt".to_owned(),
                offset: Some(2),
                limit: Some(1),
                byte_offset: None,
                max_bytes: None,
            },
        )
        .await
        .expect("read line 2");
    assert_eq!(line_card.start_line, 2);
    assert_eq!(line_card.shown_lines, 1);
    assert_eq!(line_card.content.as_deref(), Some("line2-🚀\n"));
    assert!(line_card.truncated);
}

#[tokio::test]
async fn atomic_write_failure_and_cleanup_leaves_no_partial_or_temp_files() {
    let (dir, gate, rt) = make_work_fixture("sess-atom", "grant-atom");
    let work_root = dir.path().join("work");
    fs::write(work_root.join("target.txt"), "original-bytes").expect("seed");

    // Pre-cancelled write refuses before rename and leaves original bytes + zero temp files.
    let (tx, rx) = watch::channel(true);
    let _keep = tx;
    let err = rt
        .run_write(
            "c-cancel",
            "sess-atom",
            Some("grant-atom"),
            WriteToolInput {
                path: "target.txt".to_owned(),
                content: "partial-should-not-appear".to_owned(),
            },
            rx,
        )
        .await
        .expect_err("cancelled write must fail");
    assert!(matches!(err, ToolDispatchError::Cancelled { .. }));
    assert_eq!(
        fs::read_to_string(work_root.join("target.txt")).unwrap(),
        "original-bytes"
    );
    assert_no_temp_files(&work_root);

    // Revoked grant write fails and leaves original bytes + zero temp files.
    gate.revoke("sess-atom");
    let err = rt
        .run_write(
            "c-revoked",
            "sess-atom",
            Some("grant-atom"),
            WriteToolInput {
                path: "target.txt".to_owned(),
                content: "revoked-write".to_owned(),
            },
            no_cancel(),
        )
        .await
        .expect_err("revoked write must fail");
    assert!(matches!(err, ToolDispatchError::WorkGrantRevoked { .. }));
    assert_eq!(
        fs::read_to_string(work_root.join("target.txt")).unwrap(),
        "original-bytes"
    );
    assert_no_temp_files(&work_root);
}

#[tokio::test]
async fn bash_pipe_backpressure_truncation_progress_and_timeout() {
    let (_dir, _gate, rt) = make_work_fixture("sess-bash", "grant-bash");
    let mut progress_rx = rt.subscribe_progress();

    // Generate >256 KiB of stdout (> typical 64 KiB Linux pipe buffer) to prove drainer prevents deadlock.
    let card = rt
        .run_bash(
            "c-backpressure",
            "sess-bash",
            Some("grant-bash"),
            BashToolInput {
                command: "dd if=/dev/zero bs=4096 count=80 2>/dev/null | tr '\\0' 'A'".to_owned(),
                cwd: None,
                timeout_ms: Some(10_000),
                max_bytes: Some(2048),
                max_lines: None,
                env: BTreeMap::new(),
                sandbox_mode: Some("off".to_owned()),
            },
            no_cancel(),
        )
        .await
        .expect("backpressure command must finish cleanly");
    assert_eq!(card.exit_code, 0);
    assert!(card.truncated);
    assert!(!card.timed_out);
    assert!(!card.cancelled);
    assert_eq!(card.stdout.len(), 2048);
    assert_eq!(card.total_stdout_bytes, 80 * 4096);
    assert!(progress_rx.try_recv().is_ok(), "expected at least one progress event");

    // Hard timeout kills slow command and sets timed_out = true.
    let timed = rt
        .run_bash(
            "c-timeout",
            "sess-bash",
            Some("grant-bash"),
            BashToolInput {
                command: "sleep 15".to_owned(),
                cwd: None,
                timeout_ms: Some(150),
                max_bytes: None,
                max_lines: None,
                env: BTreeMap::new(),
                sandbox_mode: Some("off".to_owned()),
            },
            no_cancel(),
        )
        .await
        .expect("timeout returns structured card");
    assert!(timed.timed_out);
    assert_eq!(timed.exit_code, -1);
}

#[tokio::test]
async fn bash_environment_filtering_scrubs_host_and_extra_secrets() {
    let (dir, _gate, rt) = make_work_fixture("sess-env", "grant-env");
    let work_root = dir.path().join("work");

    let mut extra = BTreeMap::new();
    extra.insert("SAFE_FLAG".to_owned(), "enabled".to_owned());
    extra.insert("OPENAI_API_KEY".to_owned(), "sk-leaked-123".to_owned());
    extra.insert("ULTRON_SECRET_TOKEN".to_owned(), "tok-leaked-456".to_owned());
    extra.insert("DATABASE_URL".to_owned(), "postgres://secret".to_owned());

    let filtered = build_filtered_env(&work_root, &extra);
    assert_eq!(filtered.get("SAFE_FLAG").map(String::as_str), Some("enabled"));
    assert!(!filtered.contains_key("OPENAI_API_KEY"));
    assert!(!filtered.contains_key("ULTRON_SECRET_TOKEN"));
    assert!(!filtered.contains_key("DATABASE_URL"));

    let card = rt
        .run_bash(
            "c-env",
            "sess-env",
            Some("grant-env"),
            BashToolInput {
                command: "env".to_owned(),
                cwd: None,
                timeout_ms: Some(5_000),
                max_bytes: None,
                max_lines: None,
                env: extra,
                sandbox_mode: Some("off".to_owned()),
            },
            no_cancel(),
        )
        .await
        .expect("env command");
    assert_eq!(card.exit_code, 0);
    assert!(card.stdout.contains("SAFE_FLAG=enabled"));
    assert!(!card.stdout.contains("sk-leaked-123"));
    assert!(!card.stdout.contains("tok-leaked-456"));
    assert!(!card.stdout.contains("postgres://secret"));
}

#[tokio::test]
async fn deny_outside_work_grant_and_protected_roots() {
    let (dir, gate, rt) = make_work_fixture("sess-perm", "grant-perm");
    let work_root = dir.path().join("work");
    let protected_file = dir.path().join("roam-data").join("vault.db");
    fs::write(&protected_file, "secret").expect("seed protected");

    // 1. Missing grant for unknown session.
    let err = rt
        .run_read(
            "sess-none",
            None,
            ReadToolInput {
                path: "a.txt".to_owned(),
                offset: None,
                limit: None,
                byte_offset: None,
                max_bytes: None,
            },
        )
        .await
        .expect_err("missing grant");
    assert!(matches!(err, ToolDispatchError::WorkGrantMissing { .. }));

    // 2. Traversal outside work root.
    let err = rt
        .run_read(
            "sess-perm",
            Some("grant-perm"),
            ReadToolInput {
                path: "../roam-data/vault.db".to_owned(),
                offset: None,
                limit: None,
                byte_offset: None,
                max_bytes: None,
            },
        )
        .await
        .expect_err("traversal denied");
    assert!(matches!(err, ToolDispatchError::OutsideWorkRoot { .. }));

    // 3. Direct absolute path to protected root.
    let err = rt
        .run_read(
            "sess-perm",
            Some("grant-perm"),
            ReadToolInput {
                path: protected_file.to_string_lossy().into_owned(),
                offset: None,
                limit: None,
                byte_offset: None,
                max_bytes: None,
            },
        )
        .await
        .expect_err("protected root denied");
    assert!(matches!(err, ToolDispatchError::ProtectedPath { .. }));

    // 4. Symlink inside work_root pointing to protected file.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&protected_file, work_root.join("sneaky-link")).expect("symlink");
        let err = rt
            .run_read(
                "sess-perm",
                Some("grant-perm"),
                ReadToolInput {
                    path: "sneaky-link".to_owned(),
                    offset: None,
                    limit: None,
                    byte_offset: None,
                    max_bytes: None,
                },
            )
            .await
            .expect_err("symlink to protected root denied");
        assert!(matches!(
            err,
            ToolDispatchError::ProtectedPath { .. } | ToolDispatchError::OutsideWorkRoot { .. }
        ));
    }

    // 5. Read-only grant allows read, denies write/edit/bash.
    fs::write(work_root.join("ro.txt"), "hello").expect("seed ro");
    gate.grant(
        ToolWorkGrant::read_only("grant-ro", "sess-ro", "machine-local", work_root).with_sandbox_mode(SandboxMode::Off),
    );
    let read_ok = rt
        .run_read(
            "sess-ro",
            Some("grant-ro"),
            ReadToolInput {
                path: "ro.txt".to_owned(),
                offset: None,
                limit: None,
                byte_offset: None,
                max_bytes: None,
            },
        )
        .await
        .expect("read allowed on read-only grant");
    assert_eq!(read_ok.content.as_deref(), Some("hello"));

    let write_denied = rt
        .run_write(
            "c-ro-w",
            "sess-ro",
            Some("grant-ro"),
            WriteToolInput {
                path: "ro.txt".to_owned(),
                content: "mutated".to_owned(),
            },
            no_cancel(),
        )
        .await
        .expect_err("write denied on read-only grant");
    assert!(matches!(write_denied, ToolDispatchError::MachineAccessDenied { .. }));
}

#[tokio::test]
async fn cancellation_propagates_and_kills_child_process_group() {
    let (dir, _gate, rt) = make_work_fixture("sess-cancel", "grant-cancel");
    let mut progress_rx = rt.subscribe_progress();
    let rt_task = Arc::clone(&rt);
    let handle = tokio::spawn(async move {
        rt_task
            .run_bash(
                "call-cancel-pg",
                "sess-cancel",
                Some("grant-cancel"),
                BashToolInput {
                    command: "sleep 30 & echo $!; wait".to_owned(),
                    cwd: None,
                    timeout_ms: Some(15_000),
                    max_bytes: None,
                    max_lines: None,
                    env: BTreeMap::new(),
                    sandbox_mode: Some("off".to_owned()),
                },
                no_cancel(),
            )
            .await
    });

    let mut acc = String::new();
    let grandchild_pid = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let ev = progress_rx.recv().await.expect("progress event");
            if ev.call_id == "call-cancel-pg" && ev.stream == "stdout" {
                acc.push_str(&ev.chunk);
                if let Some(line) = acc.lines().next()
                    && let Ok(pid) = line.trim().parse::<i32>()
                {
                    break pid;
                }
            }
        }
    })
    .await
    .expect("grandchild pid should be emitted on stdout");

    assert!(rt.cancel_call("call-cancel-pg"));
    let card = handle.await.expect("join").expect("cancelled bash returns card");
    assert!(card.cancelled);
    assert_eq!(card.exit_code, -1);

    #[cfg(unix)]
    {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut alive = true;
        while std::time::Instant::now() < deadline {
            alive = rustix::process::Pid::from_raw(grandchild_pid)
                .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok());
            if !alive {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            !alive,
            "grandchild pid {grandchild_pid} must be killed by process-group cancel"
        );
    }
    let _ = dir;
}

#[tokio::test]
async fn rlm_file_operations_share_identical_work_gate() {
    let (dir, gate, _rt) = make_work_fixture("sess-rlm", "grant-rlm");
    let work_root = dir.path().join("work");

    let handler = RoamRlmInnerHandler::new(
        ScopeIdentity {
            session_id: "sess-rlm".to_owned(),
            epoch: 1,
        },
        SessionAccessContext {
            person_id: "owner".to_owned(),
            role: ShareRole::Editor,
            work_lease_id: "grant-rlm".to_owned(),
            epoch: 1,
            revoked_tools: HashSet::new(),
            work_revoked: false,
        },
        Arc::new(AtomicBool::new(false)),
        RoamRlmHandlerDeps {
            workspace_root: work_root.clone(),
            runtime: tokio::runtime::Handle::current(),
            dispatcher: None,
            storage: None,
            work_gate: Some(Arc::clone(&gate)),
            model_callback: None,
            child_callback: None,
        },
    );
    let signal = Signal::new();

    // 1. Write via RLM succeeds under active Work grant.
    let mut write_payload = Map::new();
    write_payload.insert("path".to_owned(), json!("rlm_note.txt"));
    write_payload.insert("content".to_owned(), json!("v1-from-rlm"));
    let w_res = handler
        .handle("files.write", write_payload, &signal)
        .expect("rlm write under active grant");
    assert_eq!(w_res["path"], "rlm_note.txt");

    // 2. Read via RLM succeeds.
    let mut read_payload = Map::new();
    read_payload.insert("path".to_owned(), json!("rlm_note.txt"));
    let r_res = handler
        .handle("files.read", read_payload.clone(), &signal)
        .expect("rlm read");
    assert_eq!(r_res["content"], "v1-from-rlm");

    // 3. Edit via RLM succeeds.
    let mut edit_payload = Map::new();
    edit_payload.insert("path".to_owned(), json!("rlm_note.txt"));
    edit_payload.insert("oldText".to_owned(), json!("v1-from-rlm"));
    edit_payload.insert("newText".to_owned(), json!("v2-from-rlm"));
    let e_res = handler.handle("files.edit", edit_payload, &signal).expect("rlm edit");
    assert_eq!(e_res["replacements"], 1);
    assert_eq!(
        fs::read_to_string(work_root.join("rlm_note.txt")).unwrap(),
        "v2-from-rlm"
    );

    // 4. Protected root is blocked through RLM too.
    let mut prot_payload = Map::new();
    prot_payload.insert(
        "path".to_owned(),
        json!(
            dir.path()
                .join("roam-data")
                .join("secret.txt")
                .to_string_lossy()
                .into_owned()
        ),
    );
    assert!(handler.handle("files.read", prot_payload, &signal).is_err());

    gate.revoke("sess-rlm");
    assert!(handler.handle("files.read", read_payload, &signal).is_err());
    let mut edit2 = Map::new();
    edit2.insert("path".to_owned(), json!("rlm_note.txt"));
    edit2.insert("oldText".to_owned(), json!("v2-from-rlm"));
    edit2.insert("newText".to_owned(), json!("v3-should-not-happen"));
    assert!(handler.handle("files.edit", edit2, &signal).is_err());
    assert_eq!(
        fs::read_to_string(work_root.join("rlm_note.txt")).unwrap(),
        "v2-from-rlm"
    );
}

#[tokio::test]
async fn live_real_surface_four_tools_and_revoke_between_read_and_edit() {
    let (dir, gate, rt) = make_work_fixture("sess-live", "grant-live");
    let work_root = dir.path().join("work");

    let authorizer = Arc::new(DefaultToolAuthorizer::new());
    let registry = ThingToolRegistry::new(authorizer);
    register_coding_tools(&registry, Arc::clone(&rt)).expect("register coding tools");

    let defs = registry.definitions();
    let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    for expected in CODING_TOOL_NAMES {
        assert!(names.contains(expected), "missing registered tool {expected}");
    }
    assert!(coding_tool_codemode_declarations().contains("declare namespace pi__tools__coding"));

    let storage =
        RoamSessionStorage::open_in_memory("sess-live", ".", 1, Arc::new(EpochFence::new(1))).expect("session storage");
    let access = SessionAccessContext {
        person_id: "owner".to_owned(),
        role: ShareRole::Editor,
        work_lease_id: "grant-live".to_owned(),
        epoch: 1,
        revoked_tools: HashSet::new(),
        work_revoked: false,
    };

    let (_cancel_tx, cancel_rx) = watch::channel(false);

    // 1. write
    let w = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "live-1".to_owned(),
                turn_id: "turn-1".to_owned(),
                session_id: "sess-live".to_owned(),
                tool_name: "write".to_owned(),
                arguments: json!({ "path": "app.txt", "content": "hello world\n" }),
                caller_access: access.clone(),
                deadline_ms: None,
            },
            cancel_rx.clone(),
        )
        .await;
    assert!(matches!(w, ToolCallOutcome::Succeeded { .. }), "write failed: {w:?}");
    assert_eq!(fs::read_to_string(work_root.join("app.txt")).unwrap(), "hello world\n");

    // 2. read
    let r = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "live-2".to_owned(),
                turn_id: "turn-1".to_owned(),
                session_id: "sess-live".to_owned(),
                tool_name: "read".to_owned(),
                arguments: json!({ "path": "app.txt" }),
                caller_access: access.clone(),
                deadline_ms: None,
            },
            cancel_rx.clone(),
        )
        .await;
    let read_val = match r {
        ToolCallOutcome::Succeeded { output, .. } => output,
        other => panic!("expected Succeeded read outcome, got {other:?}"),
    };
    assert_eq!(read_val["content"], "hello world\n");

    // 3. edit
    let e1 = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "live-3".to_owned(),
                turn_id: "turn-1".to_owned(),
                session_id: "sess-live".to_owned(),
                tool_name: "edit".to_owned(),
                arguments: json!({ "path": "app.txt", "oldText": "world", "newText": "roam" }),
                caller_access: access.clone(),
                deadline_ms: None,
            },
            cancel_rx.clone(),
        )
        .await;
    assert!(matches!(e1, ToolCallOutcome::Succeeded { .. }));
    assert_eq!(fs::read_to_string(work_root.join("app.txt")).unwrap(), "hello roam\n");

    // 4. bash
    let b = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "live-4".to_owned(),
                turn_id: "turn-1".to_owned(),
                session_id: "sess-live".to_owned(),
                tool_name: "bash".to_owned(),
                arguments: json!({ "command": "cat app.txt", "sandboxMode": "off" }),
                caller_access: access.clone(),
                deadline_ms: None,
            },
            cancel_rx.clone(),
        )
        .await;
    let bash_val = match b {
        ToolCallOutcome::Succeeded { output, .. } => output,
        other => panic!("expected Succeeded bash outcome, got {other:?}"),
    };
    assert_eq!(bash_val["stdout"], "hello roam\n");
    assert_eq!(bash_val["exitCode"], 0);

    gate.revoke("sess-live");
    let e2 = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "live-5".to_owned(),
                turn_id: "turn-1".to_owned(),
                session_id: "sess-live".to_owned(),
                tool_name: "edit".to_owned(),
                arguments: json!({ "path": "app.txt", "oldText": "roam", "newText": "revoked" }),
                caller_access: access,
                deadline_ms: None,
            },
            cancel_rx,
        )
        .await;
    assert!(
        !matches!(e2, ToolCallOutcome::Succeeded { .. }),
        "expected revoked edit denial, got {e2:?}"
    );
    assert_eq!(fs::read_to_string(work_root.join("app.txt")).unwrap(), "hello roam\n");
}

async fn http_json_call(addr: SocketAddr, method: &str, path: &str, token: Option<&str>, body: &[u8]) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        addr.port(),
        body.len()
    );
    if let Some(tok) = token {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write head");
    stream.write_all(body).await.expect("write body");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read resp");
    let text = String::from_utf8_lossy(&raw);
    let (head, body_str) = text.split_once("\r\n\r\n").expect("http response framing");
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .expect("status code");
    let parsed = serde_json::from_str(body_str).unwrap_or(Value::Null);
    (status, parsed)
}

#[tokio::test]
async fn http_routes_primary_and_p4_mirror_authenticated() {
    let (_dir, _gate, rt) = make_work_fixture("sess-http", "grant-http");
    let identity = Arc::new(IdentityStore::open_in_memory().expect("identity store"));
    let now = wall_now_ms();
    let owner = identity.ensure_owner("Tools Owner", now).expect("owner");
    assert_eq!(owner.role, PersonRole::Owner);
    let (_, owner_link_tok, _) = identity.mint_owner_link(now).expect("mint link");
    let issued = identity
        .redeem_owner_link(&owner_link_tok, "Tools Owner", now)
        .expect("redeem");

    let router = Arc::new(HttpRouter::new_with_identity(
        SharedHostPolicy::new(HostPolicy::default(), Arc::new(SignInLinks::default())),
        ChordReactor::new(ReactorConfig::standard()),
        WsConfig::chord(),
        Arc::clone(&identity),
    ));
    mount_coding_tool_routes(&router, Arc::clone(&rt), Arc::clone(&identity));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router_srv = Arc::clone(&router);
    let srv_task = tokio::spawn(async move {
        loop {
            let Ok((stream, peer)) = listener.accept().await else {
                break;
            };
            let r = Arc::clone(&router_srv);
            tokio::spawn(async move {
                r.handle_connection(stream, peer, addr).await;
            });
        }
    });

    let (unauth_status, _) = http_json_call(addr, "GET", TOOLS_DECLARATIONS_PATH, None, b"").await;
    assert_eq!(unauth_status, 401);

    let tok = Some(issued.token.as_str());
    for path in [TOOLS_DECLARATIONS_PATH, "/_ultron-roam/tools/declarations"] {
        let (status, body) = http_json_call(addr, "GET", path, tok, b"").await;
        assert_eq!(status, 200);
        assert_eq!(body["ok"], true);
        assert_eq!(
            body["tools"].as_array().map(Vec::len),
            Some(coding_tool_definitions().len())
        );
    }

    let (w_status, _) = http_json_call(
        addr,
        "POST",
        TOOLS_WRITE_PATH,
        tok,
        &serde_json::to_vec(&json!({
            "sessionId": "sess-http",
            "grantId": "grant-http",
            "path": "http.txt",
            "content": "http-v1"
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(w_status, 200);

    let (r_status, r_body) = http_json_call(
        addr,
        "POST",
        "/_ultron-roam/tools/read",
        tok,
        &serde_json::to_vec(&json!({
            "sessionId": "sess-http",
            "grantId": "grant-http",
            "path": "http.txt"
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(r_status, 200);
    assert_eq!(r_body["card"]["content"], "http-v1");

    let (e_status, _) = http_json_call(
        addr,
        "POST",
        TOOLS_EDIT_PATH,
        tok,
        &serde_json::to_vec(&json!({
            "sessionId": "sess-http",
            "grantId": "grant-http",
            "path": "http.txt",
            "oldText": "http-v1",
            "newText": "http-v2"
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(e_status, 200);

    let (b_status, b_body) = http_json_call(
        addr,
        "POST",
        "/_ultron-roam/tools/bash",
        tok,
        &serde_json::to_vec(&json!({
            "sessionId": "sess-http",
            "grantId": "grant-http",
            "command": "cat http.txt",
            "sandboxMode": "off"
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(b_status, 200);
    assert_eq!(b_body["card"]["stdout"], "http-v2");

    let (c_status, _) = http_json_call(
        addr,
        "POST",
        TOOLS_CANCEL_PATH,
        tok,
        &serde_json::to_vec(&json!({ "sessionId": "sess-http" })).unwrap(),
    )
    .await;
    assert_eq!(c_status, 200);
    srv_task.abort();
    let _ = (TOOLS_READ_PATH, TOOLS_BASH_PATH);
}

#[tokio::test]
async fn perf_noop_bash_dispatch_overhead_within_75ms_p95() {
    let (_dir, _gate, rt) = make_work_fixture("sess-perf", "grant-perf");
    rt.set_limits(CodingToolLimits::default());

    // Warmup
    for i in 0..5 {
        let card = rt
            .run_bash(
                &format!("warmup-{i}"),
                "sess-perf",
                Some("grant-perf"),
                BashToolInput {
                    command: "true".to_owned(),
                    cwd: None,
                    timeout_ms: Some(5_000),
                    max_bytes: None,
                    max_lines: None,
                    env: BTreeMap::new(),
                    sandbox_mode: Some("off".to_owned()),
                },
                no_cancel(),
            )
            .await
            .expect("warmup bash");
        assert_eq!(card.exit_code, 0);
    }

    let mut overheads = Vec::with_capacity(40);
    for i in 0..40 {
        let card = rt
            .run_bash(
                &format!("perf-{i}"),
                "sess-perf",
                Some("grant-perf"),
                BashToolInput {
                    command: "true".to_owned(),
                    cwd: None,
                    timeout_ms: Some(5_000),
                    max_bytes: None,
                    max_lines: None,
                    env: BTreeMap::new(),
                    sandbox_mode: Some("off".to_owned()),
                },
                no_cancel(),
            )
            .await
            .expect("perf bash");
        assert_eq!(card.exit_code, 0);
        overheads.push(card.timing.overhead_ms);
    }
    overheads.sort_by(f64::total_cmp);
    let p50 = overheads[overheads.len() / 2];
    let p95 = overheads[(overheads.len() * 95) / 100];
    println!("tool_dispatch perf no-op bash overhead: p50={p50:.3}ms p95={p95:.3}ms (cap=75.0ms)");
    assert!(
        p95 <= 75.0,
        "no-op bash dispatch overhead p95 {p95:.3}ms exceeded 75.0ms cap"
    );
}

fn assert_no_temp_files(dir: &Path) {
    for entry in fs::read_dir(dir).expect("read_dir") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
        let name = name.to_string_lossy();
        assert!(!name.starts_with(".roam-tool-tmp-"), "leftover temp file found: {name}");
    }
}
