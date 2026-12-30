//! Local control protocol tests (`crates/roam-server/src/local.rs` & `lease.rs`):
//! newline-delimited JSON framing, backward-compatible status defaults, malformed frames,
//! `SO_PEERCRED` policy enforcement, and version mismatch semantics.

use roam_server::{
    ApplyingStatus, DEFAULT_HOST, FailedStartEntry, LeaseError, LocalAnswer, LocalError, LocalRequest, MAX_FRAME_BYTES,
    PeerAuthPolicy, decode_answer, decode_request, encode_frame, read_bounded_line,
};
use serde_json::json;
use std::path::PathBuf;

#[test]
fn local_request_and_answer_round_trip() {
    let requests = [
        LocalRequest::Status,
        LocalRequest::Command {
            name: "stop".to_owned(),
            args: None,
        },
        LocalRequest::Command {
            name: "ping".to_owned(),
            args: Some(json!({"seq": 42})),
        },
    ];
    for req in &requests {
        let wire = encode_frame(req).expect("encode request");
        assert!(wire.ends_with(b"\n"), "encoded frame must end with LF");
        assert!(!wire[..wire.len() - 1].contains(&b'\n'), "no embedded newlines");
        let decoded = decode_request(&wire).expect("decode request");
        assert_eq!(&decoded, req);
    }

    let answers = [
        LocalAnswer::Starting {
            pid: 1234,
            epoch: 1,
            started_at_ms: 1_700_000_000_000,
            step: Some("binding listener".to_owned()),
        },
        LocalAnswer::Running {
            pid: 1234,
            epoch: 2,
            port: 41234,
            host: "0.0.0.0".to_owned(),
            public_hosts: vec!["roam.example.test".to_owned()],
            data_dir: PathBuf::from("/var/lib/ultron-roam/default"),
            version: "1.0.2".to_owned(),
            build: Some("abc1234".to_owned()),
            started_at_ms: 1_700_000_000_500,
            supervisor_pid: Some(1200),
            applying: Some(ApplyingStatus {
                on: "plugin-a".to_owned(),
                since: 1_700_000_000_900,
            }),
            failed_starts: vec![FailedStartEntry {
                at: 1_700_000_000_100,
                exit: 1,
                code: Some("port".to_owned()),
            }],
            failing: vec!["acme.broken".to_owned()],
        },
        LocalAnswer::Stopping { pid: 1234, epoch: 2 },
        LocalAnswer::Stopped,
        LocalAnswer::Answer {
            value: json!({"ok": true}),
        },
        LocalAnswer::Error {
            code: "unknown_command".to_owned(),
            message: "unknown command".to_owned(),
        },
    ];
    for ans in &answers {
        let wire = encode_frame(ans).expect("encode answer");
        let decoded = decode_answer(&wire).expect("decode answer");
        assert_eq!(&decoded, ans);
    }
}

#[test]
fn backward_compatible_minimal_and_camel_case_status_payloads() {
    // Earlier builds may omit evolutionary fields (`epoch`, `host`, `public_hosts`, `build`, etc.).
    let minimal_running = br#"{"kind":"running","pid":901,"port":3200,"version":"0.9.0"}"#;
    let decoded = decode_answer(minimal_running).expect("decode minimal running");
    match decoded {
        LocalAnswer::Running {
            pid,
            epoch,
            port,
            host,
            public_hosts,
            version,
            build,
            supervisor_pid,
            applying,
            failed_starts,
            failing,
            ..
        } => {
            assert_eq!(pid, 901);
            assert_eq!(epoch, 0);
            assert_eq!(port, 3200);
            assert_eq!(host, DEFAULT_HOST);
            assert!(public_hosts.is_empty());
            assert_eq!(version, "0.9.0");
            assert_ne!(version, env!("CARGO_PKG_VERSION"), "version mismatch detectable");
            assert!(build.is_none());
            assert!(supervisor_pid.is_none());
            assert!(applying.is_none());
            assert!(failed_starts.is_empty());
            assert!(failing.is_empty());
        }
        other => panic!("expected Running, got {other:?}"),
    }

    // Upstream camelCase field aliases decode cleanly too.
    let camel_running = br#"{"kind":"running","pid":902,"port":3201,"version":"1.0.2","publicHosts":["a.example"],"startedAt":123456,"failedStarts":[{"at":100,"exit":2}]}"#;
    let decoded_camel = decode_answer(camel_running).expect("decode camelCase running");
    match decoded_camel {
        LocalAnswer::Running {
            public_hosts,
            started_at_ms,
            failed_starts,
            ..
        } => {
            assert_eq!(public_hosts, vec!["a.example".to_owned()]);
            assert_eq!(started_at_ms, 123_456);
            assert_eq!(failed_starts.len(), 1);
            assert_eq!(failed_starts[0].exit, 2);
        }
        other => panic!("expected Running, got {other:?}"),
    }

    let minimal_starting = br#"{"kind":"starting","pid":903}"#;
    assert_eq!(
        decode_answer(minimal_starting).expect("decode minimal starting"),
        LocalAnswer::Starting {
            pid: 903,
            epoch: 0,
            started_at_ms: 0,
            step: None,
        }
    );
}

#[test]
fn malformed_and_oversized_frames_are_rejected() {
    assert!(matches!(decode_request(b""), Err(LocalError::InvalidFrame(_))));
    assert!(matches!(decode_request(b"\n"), Err(LocalError::InvalidFrame(_))));
    assert!(matches!(decode_request(b"\r\n"), Err(LocalError::InvalidFrame(_))));
    assert!(matches!(decode_request(b"{not-json"), Err(LocalError::InvalidFrame(_))));
    assert!(matches!(
        decode_request(b"{\"kind\":\"unknown_variant\"}"),
        Err(LocalError::InvalidFrame(_))
    ));
    assert!(matches!(
        decode_request(&[0xff, 0xfe, b'\n']),
        Err(LocalError::InvalidFrame(_))
    ));
    assert!(matches!(
        decode_answer(b"{\"kind\":\"running\",\"pid\":\"not-a-number\"}"),
        Err(LocalError::InvalidFrame(_))
    ));

    let oversized_line = vec![b'a'; MAX_FRAME_BYTES + 1];
    assert!(matches!(
        decode_request(&oversized_line),
        Err(LocalError::FrameTooLarge { limit }) if limit == MAX_FRAME_BYTES
    ));

    let oversized_req = LocalRequest::Command {
        name: "x".repeat(MAX_FRAME_BYTES + 16),
        args: None,
    };
    assert!(matches!(
        encode_frame(&oversized_req),
        Err(LocalError::FrameTooLarge { limit }) if limit == MAX_FRAME_BYTES
    ));
}

#[tokio::test]
async fn bounded_line_reader_enforces_limit_and_eof() {
    let mut empty: &[u8] = b"";
    assert_eq!(read_bounded_line(&mut empty, 128).await.expect("eof"), None);

    let mut two_lines: &[u8] = b"{\"kind\":\"status\"}\n{\"kind\":\"stopped\"}\n";
    let first = read_bounded_line(&mut two_lines, 128)
        .await
        .expect("first line")
        .expect("some first");
    assert_eq!(decode_request(&first).expect("req"), LocalRequest::Status);
    let second = read_bounded_line(&mut two_lines, 128)
        .await
        .expect("second line")
        .expect("some second");
    assert_eq!(decode_answer(&second).expect("ans"), LocalAnswer::Stopped);

    let big = vec![b'z'; 300];
    let mut slice: &[u8] = &big;
    assert!(matches!(
        read_bounded_line(&mut slice, 64).await,
        Err(LocalError::FrameTooLarge { limit: 64 })
    ));
}

#[test]
fn peer_auth_policy_rejects_foreign_uid() {
    let policy = PeerAuthPolicy::same_uid(1000);
    let same = roam_server::lease::PeerAuthPolicy::same_uid(1000);
    assert_eq!(policy.expected_uid(), 1000);

    let ok_cred = roam_core::ports::security::PeerCredentials {
        uid: 1000,
        gid: 1000,
        pid: Some(4242),
    };
    assert!(same.verify_credentials(ok_cred).is_ok());

    let foreign = roam_core::ports::security::PeerCredentials {
        uid: 1001,
        gid: 1001,
        pid: Some(9999),
    };
    assert_eq!(
        same.verify_credentials(foreign),
        Err(LeaseError::PeerRejected {
            expected_uid: 1000,
            actual_uid: 1001,
            pid: Some(9999),
        })
    );
}
