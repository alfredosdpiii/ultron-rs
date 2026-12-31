use roam_core::access::Audience;
use roam_core::machine::ProtectedPaths;
use roam_server::machine::file_stream::{
    FileKind, FileStreamError, FileStreamScope, ListWindowQuery, STAGE_FILE_PREFIX, WorkGrantChecker, list_window,
    lookup_mentions, read_preview, read_range_chunked, resolve_scoped_path,
};
use roam_server::machine::protocol::MachineLeaseId;
use roam_server::transfers::{ConflictPolicy, TransferService, UploadStartRequest, format_sha256_hex};
use roam_server::{BootedServer, ListenSpec, PeerAuthPolicy, ServerBootConfig, ServerPaths};
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn make_service() -> (TempDir, PathBuf, PathBuf, PathBuf, TransferService, FileStreamScope) {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let root = tmp.path().join("workspace");
    let data_dir = root.join("roam-data-protected");
    let state_dir = root.join("roam-state-protected");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&state_dir).unwrap();
    fs::write(data_dir.join("secret.db"), b"top-secret-data").unwrap();
    fs::write(state_dir.join("lease.pid"), b"12345").unwrap();

    let protected = ProtectedPaths::new(data_dir.clone(), state_dir.clone());
    let svc = TransferService::new(root.clone(), protected, "machine-alpha");
    let scope = FileStreamScope {
        machine_id: "machine-alpha".to_owned(),
        sign_in_id: "sign-in-1".to_owned(),
        work_lease_id: MachineLeaseId("lease-work-1".to_owned()),
    };
    svc.grants()
        .issue(
            "machine-alpha",
            "sign-in-1",
            MachineLeaseId("lease-work-1".to_owned()),
            Audience::People,
            vec!["use".to_owned()],
        )
        .unwrap();
    (tmp, root, data_dir, state_dir, svc, scope)
}

#[test]
fn previews_classify_text_markdown_image_binary_unsupported_and_window_huge_files() {
    let (_tmp, root, _data, _state, svc, scope) = make_service();
    let ctx = svc.context(&scope);

    fs::write(root.join("hello.txt"), b"plain text content\n").unwrap();
    fs::write(root.join("guide.md"), b"# Title\n\nBody text\n").unwrap();
    fs::write(root.join("pixel.png"), b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();
    fs::write(root.join("blob.bin"), b"\x00\x01\x02\x03\xff\xfe").unwrap();
    fs::write(root.join("unknown_bin"), b"hdr\x00\x00binary\xffpayload").unwrap();
    fs::write(root.join("archive.zip"), b"PK\x03\x04dummy").unwrap();
    let huge = "A".repeat(200_000);
    fs::write(root.join("huge.txt"), huge.as_bytes()).unwrap();

    let p_txt = read_preview(&ctx, "hello.txt", 0, None).unwrap();
    assert_eq!(p_txt.kind, FileKind::Text);
    assert_eq!(p_txt.text.as_deref(), Some("plain text content\n"));
    assert!(!p_txt.truncated);

    let p_md = read_preview(&ctx, "guide.md", 0, None).unwrap();
    assert_eq!(p_md.kind, FileKind::Markdown);
    assert!(p_md.text.as_deref().unwrap().contains("# Title"));

    let p_img = read_preview(&ctx, "pixel.png", 0, None).unwrap();
    assert_eq!(p_img.kind, FileKind::Image);
    assert_eq!(p_img.mime, "image/png");
    assert!(p_img.text.is_none());

    let p_bin = read_preview(&ctx, "blob.bin", 0, None).unwrap();
    assert_eq!(p_bin.kind, FileKind::Binary);
    assert!(p_bin.text.is_none());

    let p_sniff = read_preview(&ctx, "unknown_bin", 0, None).unwrap();
    assert_eq!(p_sniff.kind, FileKind::Binary);

    let p_zip = read_preview(&ctx, "archive.zip", 0, None).unwrap();
    assert_eq!(p_zip.kind, FileKind::Unsupported);
    assert_eq!(p_zip.mime, "application/zip");
    assert!(p_zip.text.is_none());

    let p_huge = read_preview(&ctx, "huge.txt", 0, Some(4096)).unwrap();
    assert_eq!(p_huge.kind, FileKind::Text);
    assert_eq!(p_huge.total_bytes, 200_000);
    assert_eq!(p_huge.window_bytes, 4096);
    assert!(p_huge.truncated);

    let p_tail = read_preview(&ctx, "huge.txt", 199_000, Some(4096)).unwrap();
    assert_eq!(p_tail.window_bytes, 1000);
    assert!(!p_tail.truncated);
}

#[test]
fn empty_folder_hidden_protected_unsafe_paths_and_symlink_escape_are_enforced() {
    let (_tmp, root, data_dir, _state, svc, scope) = make_service();
    let ctx = svc.context(&scope);

    fs::create_dir_all(root.join("empty_dir")).unwrap();
    fs::write(root.join(".secret_dot"), b"hidden").unwrap();
    fs::write(root.join(".gitignore"), b"target/\n").unwrap();
    fs::write(root.join("Thumbs.db"), b"junk").unwrap();
    fs::write(root.join("visible.txt"), b"ok").unwrap();

    let outside = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let outside_file = outside.path().join("outside.txt");
    fs::write(&outside_file, b"outside-secret").unwrap();
    symlink(&outside_file, root.join("escape_link.txt")).unwrap();
    symlink(data_dir.join("secret.db"), root.join("protected_link.db")).unwrap();

    let empty = list_window(
        &ctx,
        &ListWindowQuery {
            rel_dir: "empty_dir",
            offset: 0,
            limit: 100,
            filter: None,
            include_hidden: false,
        },
    )
    .unwrap();
    assert!(empty.entries.is_empty());
    assert_eq!(empty.total, 0);
    assert!(!empty.has_more);

    let listed = list_window(
        &ctx,
        &ListWindowQuery {
            rel_dir: "",
            offset: 0,
            limit: 100,
            filter: None,
            include_hidden: false,
        },
    )
    .unwrap();
    let names: Vec<&str> = listed.entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"visible.txt"));
    assert!(names.contains(&".gitignore"));
    assert!(!names.contains(&".secret_dot"));
    assert!(!names.contains(&"Thumbs.db"));
    assert!(!names.contains(&"roam-data-protected"));
    assert!(!names.contains(&"roam-state-protected"));
    assert!(!names.contains(&"escape_link.txt"));
    assert!(!names.contains(&"protected_link.db"));

    assert!(matches!(
        resolve_scoped_path(&root, svc.protected(), "../etc/passwd"),
        Err(FileStreamError::InvalidPath { .. })
    ));
    assert!(matches!(
        resolve_scoped_path(&root, svc.protected(), "foo\0bar"),
        Err(FileStreamError::InvalidPath { .. })
    ));
    assert!(matches!(
        resolve_scoped_path(&root, svc.protected(), "roam-data-protected/secret.db"),
        Err(FileStreamError::ProtectedPath { .. })
    ));
    assert!(matches!(
        resolve_scoped_path(&root, svc.protected(), "escape_link.txt"),
        Err(FileStreamError::SymlinkRace { .. })
    ));
    assert!(matches!(
        resolve_scoped_path(&root, svc.protected(), "protected_link.db"),
        Err(FileStreamError::ProtectedPath { .. } | FileStreamError::SymlinkRace { .. })
    ));

    let mentions = lookup_mentions(&ctx, "vis", 10).unwrap();
    assert_eq!(mentions.len(), 1);
    assert_eq!(mentions[0].machine_id, "machine-alpha");
    assert_eq!(mentions[0].path, "visible.txt");
}

#[test]
fn range_reads_and_mid_stream_work_revocation_emit_zero_bytes_after_denial() {
    let (_tmp, root, _data, _state, svc, scope) = make_service();
    let payload: Vec<u8> = (0..65_536u32).map(|i| (i % 251) as u8).collect();
    fs::write(root.join("stream.dat"), &payload).unwrap();

    let ctx = svc.context(&scope);
    let mut partial = Vec::new();
    let summary = read_range_chunked(&ctx, "stream.dat", Some("bytes=100-199"), 32, |c| {
        partial.extend_from_slice(c);
        Ok(())
    })
    .unwrap();
    assert_eq!(partial, &payload[100..=199]);
    assert_eq!(summary.bytes_emitted, 100);
    assert_eq!(
        summary.range.unwrap().content_range_header(summary.total_bytes),
        "bytes 100-199/65536"
    );

    let err = read_range_chunked(&ctx, "stream.dat", Some("bytes=999999-"), 32, |_| Ok(())).unwrap_err();
    assert_eq!(err.http_status(), 416);

    // Revoke Work grant after the very first chunk: zero bytes may be emitted afterwards!
    let mut chunks_seen = 0usize;
    let mut bytes_after_revoke = 0usize;
    let mut revoked = false;
    let res = read_range_chunked(&ctx, "stream.dat", Some("bytes=0-65535"), 4096, |chunk| {
        if revoked {
            bytes_after_revoke += chunk.len();
        }
        chunks_seen += 1;
        if chunks_seen == 1 {
            assert!(svc.grants().revoke_lease(&scope.work_lease_id));
            revoked = true;
        }
        Ok(())
    });
    assert!(matches!(res, Err(FileStreamError::Forbidden { .. })));
    assert_eq!(res.unwrap_err().http_status(), 403);
    assert_eq!(chunks_seen, 1);
    assert_eq!(bytes_after_revoke, 0);
}

#[test]
fn upload_staging_permissions_conflict_policies_and_cancel_cleanup() {
    let (_tmp, root, _data, _state, svc, scope) = make_service();
    let ctx = svc.context(&scope);

    let body = b"hello atomic streamed upload world";
    let digest = format_sha256_hex(&Sha256::digest(body));
    let start = svc
        .uploads()
        .start(
            &ctx,
            &UploadStartRequest {
                dir: String::new(),
                filename: "report.txt".to_owned(),
                total_bytes: Some(body.len() as u64),
                conflict: ConflictPolicy::Fail,
                expected_sha256: Some(digest.clone()),
            },
        )
        .unwrap();
    svc.uploads()
        .append_chunk(&ctx, &start.upload_id, 0, &body[..10])
        .unwrap();

    let stage_path = root.join(format!("{STAGE_FILE_PREFIX}{}.part", start.upload_id));
    let mode = fs::metadata(&stage_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let listing_mid = list_window(
        &ctx,
        &ListWindowQuery {
            rel_dir: "",
            offset: 0,
            limit: 100,
            filter: None,
            include_hidden: true,
        },
    )
    .unwrap();
    assert!(listing_mid.entries.is_empty(), "half upload must never be visible");

    svc.uploads()
        .append_chunk(&ctx, &start.upload_id, 10, &body[10..])
        .unwrap();
    let done = svc.uploads().finish(&ctx, &start.upload_id).unwrap();
    assert_eq!(done.name, "report.txt");
    assert_eq!(done.sha256, digest);
    assert!(!done.renamed);
    assert!(!stage_path.exists());
    assert_eq!(fs::read(root.join("report.txt")).unwrap(), body);

    let fail_err = svc
        .uploads()
        .start(
            &ctx,
            &UploadStartRequest {
                dir: String::new(),
                filename: "report.txt".to_owned(),
                total_bytes: Some(3),
                conflict: ConflictPolicy::Fail,
                expected_sha256: None,
            },
        )
        .unwrap_err();
    assert_eq!(fail_err.http_status(), 409);

    let ren = svc
        .uploads()
        .start(
            &ctx,
            &UploadStartRequest {
                dir: String::new(),
                filename: "report.txt".to_owned(),
                total_bytes: Some(4),
                conflict: ConflictPolicy::Rename,
                expected_sha256: None,
            },
        )
        .unwrap();
    svc.uploads().append_chunk(&ctx, &ren.upload_id, 0, b"v2!!").unwrap();
    let ren_done = svc.uploads().finish(&ctx, &ren.upload_id).unwrap();
    assert_eq!(ren_done.name, "report (1).txt");
    assert!(ren_done.renamed);

    let ov = svc
        .uploads()
        .start(
            &ctx,
            &UploadStartRequest {
                dir: String::new(),
                filename: "report.txt".to_owned(),
                total_bytes: Some(9),
                conflict: ConflictPolicy::Overwrite,
                expected_sha256: None,
            },
        )
        .unwrap();
    svc.uploads()
        .append_chunk(&ctx, &ov.upload_id, 0, b"overwrote")
        .unwrap();
    let ov_done = svc.uploads().finish(&ctx, &ov.upload_id).unwrap();
    assert_eq!(ov_done.name, "report.txt");
    assert_eq!(fs::read(root.join("report.txt")).unwrap(), b"overwrote");

    let aborted = svc
        .uploads()
        .start(
            &ctx,
            &UploadStartRequest {
                dir: String::new(),
                filename: "aborted.txt".to_owned(),
                total_bytes: Some(20),
                conflict: ConflictPolicy::Fail,
                expected_sha256: None,
            },
        )
        .unwrap();
    svc.uploads()
        .append_chunk(&ctx, &aborted.upload_id, 0, b"partial")
        .unwrap();
    let aborted_stage = root.join(format!("{STAGE_FILE_PREFIX}{}.part", aborted.upload_id));
    assert!(aborted_stage.exists());
    assert!(svc.uploads().cancel(&ctx, &aborted.upload_id).unwrap());
    assert!(!aborted_stage.exists());
    assert!(!root.join("aborted.txt").exists());
}

#[test]
fn ten_thousand_file_directory_first_100_rows_p95_under_500ms() {
    let (_tmp, root, _data, _state, svc, scope) = make_service();
    let big_dir = root.join("tenk");
    fs::create_dir_all(&big_dir).unwrap();
    for i in 0..10_000u32 {
        fs::File::create(big_dir.join(format!("file-{i:05}.txt"))).unwrap();
    }

    let ctx = svc.context(&scope);
    let mut samples_ms = Vec::with_capacity(35);
    for _ in 0..35 {
        let t0 = Instant::now();
        let win = list_window(
            &ctx,
            &ListWindowQuery {
                rel_dir: "tenk",
                offset: 0,
                limit: 100,
                filter: None,
                include_hidden: false,
            },
        )
        .unwrap();
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(win.total, 10_000);
        assert_eq!(win.entries.len(), 100);
        assert!(win.has_more);
        samples_ms.push(elapsed_ms);
    }
    samples_ms.sort_by(f64::total_cmp);
    let p95_idx = ((samples_ms.len() as f64 * 0.95).ceil() as usize).saturating_sub(1);
    let p95_ms = samples_ms[p95_idx];
    assert!(
        p95_ms <= 500.0,
        "expected 10k-file first-100-rows p95 <= 500ms, got {p95_ms:.2}ms"
    );
}

async fn http_req(port: u16, raw_req: &str) -> (u16, String, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(raw_req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    let split = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&buf[..split]).into_owned();
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, head, buf[split + 4..].to_vec())
}

fn short_socket_tmp_base() -> PathBuf {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Some(val) = std::env::var_os(var) {
            let path = PathBuf::from(val);
            if path.is_dir() && path.as_os_str().len() < 48 {
                return path;
            }
        }
    }
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

#[tokio::test]
async fn live_two_viewer_watch_and_http_isolation_headers_end_to_end() {
    let tmp = TempDir::new_in(short_socket_tmp_base()).unwrap();
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let data_dir = tmp.path().join("d");
    let state_dir = tmp.path().join("s");
    let rt_dir = tmp.path().join("r");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&rt_dir).unwrap();

    let cfg = ServerBootConfig {
        paths: ServerPaths {
            data_dir: data_dir.clone(),
            state_dir: state_dir.clone(),
            runtime_dir: Some(rt_dir),
            max_sun_path_bytes: 100,
        },
        listen: ListenSpec {
            host: "127.0.0.1".to_owned(),
            port: 0,
            public_hosts: Vec::new(),
        },
        no_open: true,
        epoch: Some(1),
        version: "1.0.2-test".to_owned(),
        build: None,
        auth: PeerAuthPolicy::current_user(),
        supervisor_pid: None,
        config: None,
    };
    let server = BootedServer::boot(cfg).await.unwrap();
    let port = server.port();

    let (unauth_status, _, _) = http_req(
        port,
        &format!(
            "GET /_ultron-roam/files/list HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(unauth_status, 403);

    let (st, _, grant_body) = http_req(
        port,
        &format!(
            "POST /_ultron-roam/files/grants/issue HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
        ),
    )
    .await;
    assert_eq!(st, 200);
    let grant: serde_json::Value = serde_json::from_slice(&grant_body).unwrap();
    let mid = grant["machineId"].as_str().unwrap().to_owned();
    let sid = grant["signInId"].as_str().unwrap().to_owned();
    let lid = grant["workLeaseId"].as_str().unwrap().to_owned();
    let scope_headers = format!("X-Roam-Machine-Id: {mid}\r\nX-Roam-Sign-In: {sid}\r\nX-Roam-Work-Lease: {lid}\r\n");

    let h1 = scope_headers.clone();
    let viewer1 = tokio::spawn(async move {
        http_req(
            port,
            &format!(
                "GET /_ultron-roam/files/events?since=0&waitMs=3000 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{h1}\r\n"
            ),
        )
        .await
    });
    let h2 = scope_headers.clone();
    let viewer2 = tokio::spawn(async move {
        http_req(
            port,
            &format!(
                "GET /_ultron-roam/files/events?since=0&waitMs=3000 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{h2}\r\n"
            ),
        )
        .await
    });
    tokio::task::yield_now().await;

    let start_json = serde_json::json!({
        "dir": "",
        "filename": "live-sync.md",
        "totalBytes": 16,
        "conflict": "fail"
    })
    .to_string();
    let (s_st, _, s_body) = http_req(
        port,
        &format!(
            "POST /_ultron-roam/files/uploads/start HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{scope_headers}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{start_json}",
            start_json.len()
        ),
    )
    .await;
    assert_eq!(s_st, 201);
    let upload_id = serde_json::from_slice::<serde_json::Value>(&s_body).unwrap()["uploadId"]
        .as_str()
        .unwrap()
        .to_owned();

    let chunk = "# hello viewers\n";
    let (c_st, _, _) = http_req(
        port,
        &format!(
            "POST /_ultron-roam/files/uploads/chunk?uploadId={upload_id}&offset=0 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{scope_headers}Content-Length: {}\r\n\r\n{chunk}",
            chunk.len()
        ),
    )
    .await;
    assert_eq!(c_st, 200);

    let (f_st, _, _) = http_req(
        port,
        &format!(
            "POST /_ultron-roam/files/uploads/finish?uploadId={upload_id} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{scope_headers}Content-Length: 0\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(f_st, 200);

    let (v1_st, _, v1_body) = viewer1.await.unwrap();
    let (v2_st, _, v2_body) = viewer2.await.unwrap();
    assert_eq!(v1_st, 200);
    assert_eq!(v2_st, 200);
    let v1_json: serde_json::Value = serde_json::from_slice(&v1_body).unwrap();
    let v2_json: serde_json::Value = serde_json::from_slice(&v2_body).unwrap();
    assert_eq!(v1_json["events"][0]["name"], "live-sync.md");
    assert_eq!(v2_json["events"][0]["name"], "live-sync.md");

    let (d_st, d_head, d_body) = http_req(
        port,
        &format!(
            "GET /_ultron-roam/files/download?path=live-sync.md HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{scope_headers}Range: bytes=0-6\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(d_st, 206);
    assert_eq!(d_body, b"# hello");
    assert!(d_head.contains("Content-Security-Policy: sandbox"));
    assert!(d_head.contains("X-Content-Type-Options: nosniff"));
    assert!(d_head.contains("Content-Disposition: attachment; filename=\"live-sync.md\""));
    assert!(d_head.contains("Content-Range: bytes 0-6/16"));

    let scope_obj = FileStreamScope {
        machine_id: mid,
        sign_in_id: sid,
        work_lease_id: MachineLeaseId(lid),
    };
    let svc = Arc::clone(server.transfers());
    svc.revoke_lease(&scope_obj.work_lease_id);
    assert!(svc.grants().check_read(&scope_obj).is_err());

    server.shutdown().await;
}
