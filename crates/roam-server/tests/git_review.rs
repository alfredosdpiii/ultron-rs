use roam_data::link::WsConfig;
use roam_data::reactor::{ChordReactor, ReactorConfig};
use roam_server::SignInLinks;
use roam_server::git::{
    AnchorSide, AnchorStatus, FileChangeStatus, GitReviewService, GitVcsBackend, RepoTarget, RevisionQuery,
    VCS_COMMENTS_PATH, VCS_DELIVERIES_PATH, VCS_DIFF_PATH, VCS_GRANTS_PATH, VCS_HANDOFF_PATH, VCS_STACK_PATH,
    VcsBackend, VcsBackendKind, register_git_review_routes,
};
use roam_server::http::HttpRouter;
use roam_server::identity::{IdentityStore, PersonRole, wall_now_ms};
use roam_server::origin::policy::{HostPolicy, SharedHostPolicy};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn write_file_sync(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(path, content).expect("write");
}

async fn write_async(path: PathBuf, content: &'static str) {
    tokio::task::spawn_blocking(move || write_file_sync(&path, content))
        .await
        .expect("spawn_blocking");
}

fn run_git(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("git command should spawn");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_repo(dir: &Path) {
    run_git(dir, &["init", "-b", "main"]);
    run_git(dir, &["config", "user.email", "reviewer@example.com"]);
    run_git(dir, &["config", "user.name", "Reviewer"]);
}

fn write_and_commit(dir: &Path, rel: &str, content: &str, msg: &str) {
    let full = dir.join(rel);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).expect("create parent");
    }
    std::fs::write(&full, content).expect("write file");
    run_git(dir, &["add", rel]);
    run_git(dir, &["commit", "-m", msg]);
}

async fn send_http_json(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: Option<&Value>,
) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.expect("connect router");
    let payload = body.map_or_default(|v| serde_json::to_vec(v).expect("json"));
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost:{}\r\nConnection: close\r\nContent-Length: {}\r\n",
        addr.port(),
        payload.len()
    );
    if let Some(tok) = bearer {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if !payload.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write headers");
    if !payload.is_empty() {
        stream.write_all(&payload).await.expect("write body");
    }
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let text = String::from_utf8_lossy(&buf);
    let (head, body_str) = text.split_once("\r\n\r\n").expect("http response split");
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .expect("status code");
    let json_body: Value = serde_json::from_str(body_str).unwrap_or(Value::Null);
    (status, json_body)
}

#[test]
fn git_backend_handles_unborn_head_and_remote_path() {
    let backend = GitVcsBackend;
    assert_eq!(backend.kind(), VcsBackendKind::Git);

    let unborn_dir = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    init_repo(unborn_dir.path());
    std::fs::write(unborn_dir.path().join("staged.txt"), "alpha\nbeta\n").expect("write staged");
    run_git(unborn_dir.path(), &["add", "staged.txt"]);
    std::fs::write(unborn_dir.path().join("untracked.txt"), "hello world\n").expect("write untracked");

    let unborn_target = RepoTarget {
        local_path: unborn_dir.path().to_path_buf(),
        remote_path: Some("ssh://dev.internal/srv/unborn".to_owned()),
        base_ref: None,
    };
    let unborn_stack = backend.resolve_stack(&unborn_target).expect("unborn stack");
    assert!(unborn_stack.unborn_head);
    assert!(!unborn_stack.detached_head);
    assert!(unborn_stack.commits.is_empty());
    assert!(unborn_stack.staged.has_changes);
    assert!(unborn_stack.working.has_changes);
    assert_eq!(
        unborn_stack.remote_path.as_deref(),
        Some("ssh://dev.internal/srv/unborn")
    );

    let staged_diff = backend
        .read_diff(&unborn_target, &RevisionQuery::new("staged"))
        .expect("staged diff");
    assert_eq!(staged_diff.len(), 1);
    assert_eq!(staged_diff[0].path, "staged.txt");

    let working_diff = backend
        .read_diff(&unborn_target, &RevisionQuery::new("working"))
        .expect("working diff");
    assert!(
        working_diff
            .iter()
            .any(|f| f.path == "untracked.txt" && f.status == FileChangeStatus::Untracked)
    );

    let bad_remote = RepoTarget {
        local_path: unborn_dir.path().to_path_buf(),
        remote_path: Some("not-a-remote-path".to_owned()),
        base_ref: None,
    };
    assert!(backend.resolve_stack(&bad_remote).is_err());
}

#[test]
fn git_backend_handles_detached_merge_rename_binary_whitespace_huge_missing_base_and_worktree() {
    let backend = GitVcsBackend;
    let repo_dir = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    init_repo(repo_dir.path());
    write_and_commit(
        repo_dir.path(),
        "src/app.rs",
        "fn main() {\n    let x = 1;\n}\n",
        "init main",
    );
    write_and_commit(
        repo_dir.path(),
        "old_name.txt",
        "rename line 1\nrename line 2\n",
        "add rename src",
    );

    run_git(repo_dir.path(), &["checkout", "-b", "feature/stack"]);
    write_and_commit(
        repo_dir.path(),
        "src/app.rs",
        "fn main() {\n    let x = 2;\n}\n",
        "commit 1: bump x",
    );

    run_git(repo_dir.path(), &["mv", "old_name.txt", "new_name.txt"]);
    run_git(repo_dir.path(), &["commit", "-m", "commit 2: rename file"]);

    std::fs::write(repo_dir.path().join("icon.bin"), [0u8, 159, 146, 150, 0, 1, 2, 3]).expect("write bin");
    run_git(repo_dir.path(), &["add", "icon.bin"]);
    run_git(repo_dir.path(), &["commit", "-m", "commit 3: binary asset"]);

    write_and_commit(
        repo_dir.path(),
        "src/app.rs",
        "fn main() {\n        let x = 2;\n}\n",
        "commit 4: whitespace",
    );

    run_git(repo_dir.path(), &["checkout", "-b", "side-branch", "HEAD~1"]);
    write_and_commit(repo_dir.path(), "side.txt", "from side branch\n", "side commit");
    run_git(repo_dir.path(), &["checkout", "feature/stack"]);
    run_git(
        repo_dir.path(),
        &["merge", "--no-ff", "side-branch", "-m", "merge side-branch"],
    );

    let target = RepoTarget {
        local_path: repo_dir.path().to_path_buf(),
        remote_path: None,
        base_ref: Some("main".to_owned()),
    };
    let stack = backend.resolve_stack(&target).expect("feature stack");
    assert_eq!(stack.branch, "feature/stack");
    assert!(!stack.unborn_head);
    assert!(!stack.detached_head);
    assert!(!stack.base.missing);
    assert_eq!(stack.base.resolved_ref.as_deref(), Some("main"));
    assert!(stack.has_merge_commits);
    assert!(stack.commits.len() >= 5);
    assert_eq!(stack.commits[0].title, "commit 1: bump x");
    assert!(stack.commits.last().expect("merge commit").is_merge);

    let rename_commit = stack
        .commits
        .iter()
        .find(|c| c.title.contains("rename"))
        .expect("rename");
    let rename_diffs = backend
        .read_diff(&target, &RevisionQuery::new(&rename_commit.id))
        .expect("diff");
    assert_eq!(rename_diffs[0].status, FileChangeStatus::Renamed);
    assert_eq!(rename_diffs[0].old_path.as_deref(), Some("old_name.txt"));
    assert_eq!(rename_diffs[0].path, "new_name.txt");

    let bin_commit = stack
        .commits
        .iter()
        .find(|c| c.title.contains("binary"))
        .expect("binary");
    let bin_diffs = backend
        .read_diff(&target, &RevisionQuery::new(&bin_commit.id))
        .expect("diff");
    assert!(bin_diffs[0].is_binary);

    let ws_commit = stack
        .commits
        .iter()
        .find(|c| c.title.contains("whitespace"))
        .expect("ws");
    let ws_diffs = backend
        .read_diff(&target, &RevisionQuery::new(&ws_commit.id))
        .expect("diff");
    assert!(ws_diffs[0].is_whitespace_only);

    let merge_commit = stack.commits.last().expect("merge");
    let merge_diffs = backend
        .read_diff(&target, &RevisionQuery::new(&merge_commit.id))
        .expect("diff");
    assert!(merge_diffs.iter().any(|f| f.path == "side.txt"));

    let missing_base = RepoTarget {
        local_path: repo_dir.path().to_path_buf(),
        remote_path: None,
        base_ref: Some("nonexistent-base-branch".to_owned()),
    };
    let missing_stack = backend.resolve_stack(&missing_base).expect("missing base");
    assert!(missing_stack.base.missing);
    assert!(missing_stack.base.warning.is_some());
    assert!(!missing_stack.commits.is_empty());

    let fp_before = stack.worktree_fingerprint.clone();
    let huge: String = (1..=300).map(|i| format!("let line_{i} = {i};\n")).collect();
    std::fs::write(repo_dir.path().join("src/app.rs"), huge).expect("write huge");
    let stack_dirty = backend.resolve_stack(&target).expect("dirty stack");
    assert!(stack_dirty.worktree_changed);
    assert_ne!(stack_dirty.worktree_fingerprint, fp_before);

    let trunc_query = RevisionQuery {
        revision: "working".to_owned(),
        file_path: Some("src/app.rs".to_owned()),
        max_bytes: 512,
        max_lines: 20,
    };
    let trunc_diffs = backend.read_diff(&target, &trunc_query).expect("truncated diff");
    assert_eq!(trunc_diffs.len(), 1);
    assert!(trunc_diffs[0].truncated);
    assert!(trunc_diffs[0].truncation_reason.is_some());

    run_git(repo_dir.path(), &["checkout", "--detach", "HEAD"]);
    let detached_stack = backend.resolve_stack(&target).expect("detached stack");
    assert!(detached_stack.detached_head);
    assert!(detached_stack.branch.is_empty());
}

#[tokio::test]
async fn http_routes_enforce_live_read_permissions_anchor_remapping_and_idempotent_handoff() {
    let dir = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let repo = dir.path().join("repo");
    write_async(repo.join(".keep"), "").await;
    init_repo(&repo);
    write_and_commit(&repo, "lib.rs", "pub fn alpha() -> i32 {\n    42\n}\n", "init");
    write_async(repo.join("lib.rs"), "pub fn alpha() -> i32 {\n    99\n}\n").await;

    let now = wall_now_ms();
    let identity = Arc::new(IdentityStore::open_in_memory().expect("identity"));
    let owner_person = identity.owner().expect("owner");
    let reader_person = identity
        .create_person("Reader", PersonRole::Member, now)
        .expect("create reader");
    let owner = identity
        .issue_sign_in(&owner_person.person_id, "owner-test", "test", None, now)
        .expect("owner sign in");
    let reader = identity
        .issue_sign_in(&reader_person.person_id, "reader-test", "test", None, now)
        .expect("reader sign in");

    let service = Arc::new(GitReviewService::new(Arc::new(GitVcsBackend), repo.clone()));
    let router = Arc::new(HttpRouter::new_with_identity(
        SharedHostPolicy::new(HostPolicy::new(), Arc::new(SignInLinks::new())),
        ChordReactor::new(ReactorConfig::standard()),
        WsConfig::chord(),
        Arc::clone(&identity),
    ));
    register_git_review_routes(&router, Arc::clone(&identity), Arc::clone(&service));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let srv_router = Arc::clone(&router);
    let srv_task = tokio::spawn(async move {
        while let Ok((stream, peer)) = listener.accept().await {
            let r = Arc::clone(&srv_router);
            tokio::spawn(async move {
                r.handle_connection(stream, peer, addr).await;
            });
        }
    });

    let (st_unauth, _) = send_http_json(addr, "GET", VCS_STACK_PATH, None, None).await;
    assert_eq!(st_unauth, 401);

    let (st_stack, _) = send_http_json(addr, "GET", VCS_STACK_PATH, Some(&reader.token), None).await;
    assert_eq!(st_stack, 200);
    let (st_p4, _) = send_http_json(
        addr,
        "GET",
        "/_ultron-roam/vcs/diff?rev=working",
        Some(&reader.token),
        None,
    )
    .await;
    assert_eq!(st_p4, 200);

    let comment_payload = json!({
        "filePath": "lib.rs",
        "line": 2,
        "side": AnchorSide::New,
        "revisionId": "working",
        "body": "Check magic constant 99"
    });
    let (st_create, created) = send_http_json(
        addr,
        "POST",
        VCS_COMMENTS_PATH,
        Some(&reader.token),
        Some(&comment_payload),
    )
    .await;
    assert_eq!(st_create, 201);
    let comment_id = created["id"].as_str().expect("comment id").to_owned();
    assert_eq!(created["anchor"]["status"], "current");

    write_async(repo.join("lib.rs"), "// header\npub fn alpha() -> i32 {\n    99\n}\n").await;
    let (st_shift, shifted) = send_http_json(
        addr,
        "GET",
        "/_ultron-roam/vcs/comments?rev=working",
        Some(&reader.token),
        None,
    )
    .await;
    assert_eq!(st_shift, 200);
    assert_eq!(shifted["comments"][0]["id"], comment_id);
    assert_eq!(shifted["comments"][0]["anchor"]["status"], "current");
    assert_eq!(shifted["comments"][0]["anchor"]["remappedLine"], 3);

    write_async(repo.join("lib.rs"), "// header\npub fn alpha() -> i32 {\n    100\n}\n").await;
    let (st_out, outdated) = send_http_json(
        addr,
        "GET",
        "/_ultron-roam/vcs/comments?rev=working",
        Some(&reader.token),
        None,
    )
    .await;
    assert_eq!(st_out, 200);
    assert_eq!(outdated["comments"][0]["id"], comment_id);
    assert_eq!(outdated["comments"][0]["anchor"]["status"], "outdated");
    assert_ne!(
        outdated["comments"][0]["anchor"]["status"],
        serde_json::to_value(AnchorStatus::Current).expect("val")
    );

    let handoff_payload = json!({
        "conversationId": "conv-48",
        "commentIds": [comment_id],
        "idempotencyKey": "review-batch-1"
    });
    let (st_d1, d1) = send_http_json(
        addr,
        "POST",
        VCS_HANDOFF_PATH,
        Some(&reader.token),
        Some(&handoff_payload),
    )
    .await;
    assert_eq!(st_d1, 200);
    assert_eq!(d1["duplicate"], false);

    let (st_d2, d2) = send_http_json(
        addr,
        "POST",
        VCS_HANDOFF_PATH,
        Some(&reader.token),
        Some(&handoff_payload),
    )
    .await;
    assert_eq!(st_d2, 200);
    assert_eq!(d2["duplicate"], true);
    assert_eq!(d2["deliveryId"], d1["deliveryId"]);

    let (st_list, deliveries) = send_http_json(
        addr,
        "GET",
        &format!("{VCS_DELIVERIES_PATH}?conversationId=conv-48"),
        Some(&reader.token),
        None,
    )
    .await;
    assert_eq!(st_list, 200);
    assert_eq!(deliveries["deliveries"].as_array().expect("arr").len(), 1);

    let revoke_payload = json!({
        "personId": reader_person.person_id,
        "allowRead": false
    });
    let (st_rev, _) = send_http_json(addr, "POST", VCS_GRANTS_PATH, Some(&owner.token), Some(&revoke_payload)).await;
    assert_eq!(st_rev, 200);

    for path in [
        VCS_STACK_PATH,
        &format!("{VCS_DIFF_PATH}?rev=working"),
        &format!("{VCS_COMMENTS_PATH}?rev=working"),
    ] {
        let (st_denied, _) = send_http_json(addr, "GET", path, Some(&reader.token), None).await;
        assert_eq!(st_denied, 403, "GET {path} must return 403 after read grant revoke");
    }

    srv_task.abort();
}
