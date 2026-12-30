//! End-to-end tests for `D/{link,view,reactor,sync}` over loopback `/chord` WebSockets:
//! handshake negotiation, defaults/refusals, compression, slow-subscriber resnapshot, retention gap,
//! eviction, release, duplicate calls, reply streams, cancellation, and SQLite-backed reactive views.

use roam_core::wire::{CauseKind, ChordError, ChordErrorCode, FailureCause, PartLimits, WireAddress, WireError};
use roam_data::link::WsConfig;
use roam_data::reactor::{
    CallInvocation, CallReply, ChordReactor, ContractDeclaration, ReactorConfig, ReplyChunk, chord_wire_error,
};
use roam_data::sync::{ChordSyncClient, ChordWsServer, ClientEvent};
use roam_data::view::{DependencyKey, RetentionPolicy, ViewDiffMode, snapshot_store_table};
use roam_data::{ChordSqliteStore, ColumnSpec, RowRecord, RowValue, StoreTableSchema};
use serde_json::json;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};
use websocket::{ClientHandshake, Message, MessageDecoder, encode_message};

fn room_contract() -> ContractDeclaration {
    ContractDeclaration::remote("test.room", 1, json!({"type": "object"}))
        .with_state("doc", json!({"type": "object"}), json!({"rev": 0, "body": "init"}))
        .with_method("echo", json!({"type": "object"}), json!({"type": "object"}))
        .with_method("slow", json!({"type": "object"}), json!({"type": "object"}))
        .with_method("stream", json!({"type": "object"}), json!({"type": "array"}))
        .with_tick("all", vec!["doc".into(), "echo".into(), "slow".into(), "stream".into()])
}

fn loopback_any() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

pub fn loopback_ws_slow_consumer_resnapshot_and_compression() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async {
        let mut cfg = ReactorConfig::standard();
        cfg.retention_policy = RetentionPolicy::with_limits(4, 1024 * 1024);
        cfg.in_flight_window = 1;
        cfg.max_queue_frames = 3;
        cfg.compression = true;

        let contract = room_contract();
        let fp = contract.fingerprint();
        let reactor = ChordReactor::new(cfg);
        reactor.register_contract(contract);

        let server = ChordWsServer::bind(loopback_any(), reactor.clone(), WsConfig::chord())
            .await
            .expect("bind server");
        let addr = server.local_addr();

        let mut fast = ChordSyncClient::connect_ws(
            addr,
            &WsConfig::chord(),
            "01950000-0000-7000-8000-000000000010",
            true,
            PartLimits::default(),
        )
        .await
        .expect("connect fast");
        let mut slow = ChordSyncClient::connect_ws(
            addr,
            &WsConfig::chord(),
            "01950000-0000-7000-8000-000000000011",
            true,
            PartLimits::default(),
        )
        .await
        .expect("connect slow");
        slow.set_auto_ack(false);

        let address = WireAddress {
            kind: "server".into(),
            params: json!({}),
        };
        fast.send_hold(1, "test.room", 1, &fp, &json!({}), address.clone())
            .await
            .expect("fast hold");
        slow.send_hold(1, "test.room", 1, &fp, &json!({}), address)
            .await
            .expect("slow hold");

        let ev_fast = fast.next_event().await.expect("fast bound").expect("some");
        assert!(matches!(
            ev_fast,
            ClientEvent::Bound {
                hold: 1,
                is_resnapshot: false,
                ..
            }
        ));
        let ev_slow = slow.next_event().await.expect("slow bound").expect("some");
        assert!(matches!(
            ev_slow,
            ClientEvent::Bound {
                hold: 1,
                is_resnapshot: false,
                ..
            }
        ));

        for i in 1..=12u64 {
            let body = if i == 12 {
                "compressible-chord-payload-".repeat(900)
            } else {
                format!("msg-{i}")
            };
            reactor.set_member_value("test.room", "doc", json!({"rev": i, "body": body}));
            let ev = tokio::time::timeout(Duration::from_secs(2), fast.next_event())
                .await
                .expect("fast client must not stall")
                .expect("ok")
                .expect("some");
            assert!(matches!(ev, ClientEvent::State { hold: 1, .. }));
        }

        let expected_final = reactor.member_snapshot("test.room", "doc").expect("snap").1;
        assert_eq!(fast.replica_value(1, 0), Some(&expected_final));
        assert!(
            fast.deflated_parts_received() >= 1,
            "fast client should receive deflated >16 KiB part"
        );

        slow.set_auto_ack(true);
        slow.send_ack().await.expect("slow ack");

        let mut converged = false;
        for _ in 0..4 {
            let ev = tokio::time::timeout(Duration::from_secs(2), slow.next_event())
                .await
                .expect("slow resume timeout")
                .expect("ok")
                .expect("some");
            if let ClientEvent::Bound {
                hold: 1,
                is_resnapshot: true,
                ..
            } = ev
            {
                converged = slow.replica_value(1, 0) == Some(&expected_final);
                break;
            }
        }
        assert!(converged, "slow client must cleanly resnapshot and converge");
        assert!(slow.resnapshot_count() >= 1);
        assert!(reactor.stats().resnapshots_sent >= 1);
        assert!(reactor.stats().compressed_parts_sent >= 1);

        // Release with ping/pong fence stops all further state updates to fast client.
        fast.send_release(1).await.expect("release");
        fast.send_ping().await.expect("fence ping");
        let fence_pong = tokio::time::timeout(Duration::from_secs(2), fast.next_event())
            .await
            .expect("fence pong")
            .expect("ok")
            .expect("some");
        assert_eq!(fence_pong, ClientEvent::Pong);

        reactor.set_member_value("test.room", "doc", json!({"rev": 13, "body": "after-release"}));
        let slow_ev = tokio::time::timeout(Duration::from_secs(2), slow.next_event())
            .await
            .expect("slow gets rev 13")
            .expect("ok")
            .expect("some");
        assert!(matches!(slow_ev, ClientEvent::State { hold: 1, .. }));
        fast.send_ping().await.expect("ping");
        let pong = tokio::time::timeout(Duration::from_secs(2), fast.next_event())
            .await
            .expect("pong")
            .expect("ok")
            .expect("some");
        assert_eq!(
            pong,
            ClientEvent::Pong,
            "released hold must not receive state before pong"
        );

        server.shutdown().await;
    });
}

pub fn calls_dedup_cancellation_streams_refusals_and_ws_guards() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async {
        let reactor = ChordReactor::new(ReactorConfig::standard());
        let contract = room_contract().with_admission(Arc::new(|decl, hold| {
            if hold.address.kind == "denied" {
                return Err(Box::new(FailureCause {
                    kind: CauseKind::Denied,
                    error: WireError::Chord {
                        error: ChordError {
                            code: ChordErrorCode::Forbidden,
                            reason: None,
                            message: "address denied by policy".into(),
                            details: None,
                        },
                    },
                }));
            }
            Ok(decl.grant_all())
        }));
        let fp = contract.fingerprint();
        reactor.register_contract(contract);

        let echo_runs = Arc::new(AtomicUsize::new(0));
        let echo_runs_c = echo_runs.clone();
        reactor.register_method(
            "test.room",
            "echo",
            Arc::new(move |inv: CallInvocation| {
                let runs = echo_runs_c.clone();
                Box::pin(async move {
                    let count = runs.fetch_add(1, Ordering::SeqCst) + 1;
                    CallReply::Value(Some(json!({"runs": count, "args": inv.args})))
                })
            }),
        );

        let slow_started = Arc::new(Notify::new());
        let slow_cancelled_sig = Arc::new(Notify::new());
        let slow_cancelled = Arc::new(AtomicUsize::new(0));
        let slow_started_c = slow_started.clone();
        let slow_cancelled_sig_c = slow_cancelled_sig.clone();
        let slow_cancelled_c = slow_cancelled.clone();
        reactor.register_method(
            "test.room",
            "slow",
            Arc::new(move |inv: CallInvocation| {
                let started = slow_started_c.clone();
                let sig = slow_cancelled_sig_c.clone();
                let count = slow_cancelled_c.clone();
                Box::pin(async move {
                    started.notify_one();
                    inv.cancel.cancelled().await;
                    count.fetch_add(1, Ordering::SeqCst);
                    sig.notify_one();
                    CallReply::Error(chord_wire_error(ChordErrorCode::Aborted, None, "aborted"))
                })
            }),
        );

        reactor.register_method(
            "test.room",
            "stream",
            Arc::new(move |_inv: CallInvocation| {
                Box::pin(async move {
                    let (tx, rx) = mpsc::channel(4);
                    tokio::spawn(async move {
                        let _ = tx
                            .send(ReplyChunk {
                                data: json!({"seq": 1}),
                                is_final: false,
                            })
                            .await;
                        let _ = tx
                            .send(ReplyChunk {
                                data: json!({"seq": 2}),
                                is_final: true,
                            })
                            .await;
                    });
                    CallReply::Stream(rx)
                })
            }),
        );

        let ws_cfg = WsConfig::chord().with_max_payload(2048);
        let server = ChordWsServer::bind(loopback_any(), reactor.clone(), ws_cfg.clone())
            .await
            .expect("bind");
        let addr = server.local_addr();

        let mut client = ChordSyncClient::connect_ws(
            addr,
            &ws_cfg,
            "01950000-0000-7000-8000-000000000020",
            true,
            PartLimits::default(),
        )
        .await
        .expect("connect");

        // 1. Fingerprint mismatch -> ContractMismatch Failed
        client
            .send_hold(
                10,
                "test.room",
                1,
                "0000000000000000",
                &json!({}),
                WireAddress {
                    kind: "server".into(),
                    params: json!({}),
                },
            )
            .await
            .expect("hold mismatch");
        let fail_fp = client.next_event().await.expect("ok").expect("some");
        match fail_fp {
            ClientEvent::Failed { hold: 10, cause } => {
                assert_eq!(cause.kind, CauseKind::Broken);
                assert!(matches!(
                    cause.error,
                    WireError::Chord { error } if error.code == ChordErrorCode::ContractMismatch
                ));
            }
            other => panic!("expected ContractMismatch Failed, got {other:?}"),
        }

        // 2. Coded admission refusal -> Forbidden Failed
        client
            .send_hold(
                11,
                "test.room",
                1,
                &fp,
                &json!({}),
                WireAddress {
                    kind: "denied".into(),
                    params: json!({}),
                },
            )
            .await
            .expect("hold denied");
        let fail_denied = client.next_event().await.expect("ok").expect("some");
        match fail_denied {
            ClientEvent::Failed { hold: 11, cause } => {
                assert_eq!(cause.kind, CauseKind::Denied);
                assert!(matches!(
                    cause.error,
                    WireError::Chord { error } if error.code == ChordErrorCode::Forbidden
                ));
            }
            other => panic!("expected Forbidden Failed, got {other:?}"),
        }

        // 3. Valid hold -> Bound with default value
        client
            .send_hold(
                1,
                "test.room",
                1,
                &fp,
                &json!({}),
                WireAddress {
                    kind: "server".into(),
                    params: json!({}),
                },
            )
            .await
            .expect("hold valid");
        let bound = client.next_event().await.expect("ok").expect("some");
        assert!(matches!(bound, ClientEvent::Bound { hold: 1, .. }));
        assert_eq!(client.replica_value(1, 0), Some(&json!({"rev": 0, "body": "init"})));

        // 4. Duplicate call dedup (methods sorted: 0=echo, 1=slow, 2=stream)
        client
            .send_call(100, 1, 0, Some(&json!({"x": 1})))
            .await
            .expect("call 100");
        let res1 = client.next_event().await.expect("ok").expect("some");
        assert_eq!(
            res1,
            ClientEvent::Result {
                call: 100,
                value: Some(json!({"runs": 1, "args": {"x": 1}})),
            }
        );
        client
            .send_call(100, 1, 0, Some(&json!({"x": 1})))
            .await
            .expect("dup call 100");
        let res2 = client.next_event().await.expect("ok").expect("some");
        assert_eq!(res2, res1);
        assert_eq!(echo_runs.load(Ordering::SeqCst), 1);
        assert!(reactor.stats().calls_deduped >= 1);

        // 5. Streaming reply (method 2 = stream)
        client.send_call(101, 1, 2, None).await.expect("call stream");
        let stream_res = client.next_event().await.expect("ok").expect("some");
        assert_eq!(
            stream_res,
            ClientEvent::Result {
                call: 101,
                value: Some(json!([{"seq": 1}, {"seq": 2}])),
            }
        );

        // 6. Abort cancellation (method 1 = slow) synchronized deterministically via Notify
        client.send_call(102, 1, 1, None).await.expect("call slow");
        tokio::time::timeout(Duration::from_secs(2), slow_started.notified())
            .await
            .expect("slow handler started");
        client.send_abort(102).await.expect("abort 102");
        tokio::time::timeout(Duration::from_secs(2), slow_cancelled_sig.notified())
            .await
            .expect("slow handler observed cancellation");
        client.send_ping().await.expect("ping after abort");
        let pong = tokio::time::timeout(Duration::from_secs(2), client.next_event())
            .await
            .expect("pong")
            .expect("ok")
            .expect("some");
        assert_eq!(pong, ClientEvent::Pong);
        assert_eq!(slow_cancelled.load(Ordering::SeqCst), 1);
        assert!(reactor.stats().calls_aborted >= 1);

        // 7. WS adapter rejects text frames (close 1003) and oversized frames > maxPayload (close 1009).
        assert_eq!(
            probe_ws_close_code(addr, Message::Text("hello".into())).await,
            Some(1003)
        );
        assert_eq!(
            probe_ws_close_code(addr, Message::Binary(vec![7u8; 4096])).await,
            Some(1009)
        );

        server.shutdown().await;
    });
}

async fn probe_ws_close_code(addr: SocketAddr, frame: Message) -> Option<u16> {
    let mut stream = TcpStream::connect(addr).await.expect("tcp connect");
    let hs = ClientHandshake::new(None);
    let mut req = format!("GET /chord HTTP/1.1\r\nHost: {addr}\r\n");
    for (k, v) in hs.request_headers() {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write upgrade");
    let mut resp = Vec::new();
    let header_end = tokio::time::timeout(Duration::from_secs(2), async {
        let mut chunk = [0u8; 1024];
        loop {
            if let Some(i) = resp.windows(4).position(|w| w == b"\r\n\r\n") {
                return i + 4;
            }
            let n = stream.read(&mut chunk).await.expect("read upgrade");
            assert!(n > 0, "eof before upgrade response completed");
            resp.extend_from_slice(&chunk[..n]);
        }
    })
    .await
    .expect("upgrade response timeout");
    assert!(
        std::str::from_utf8(&resp[..header_end])
            .expect("utf8")
            .starts_with("HTTP/1.1 101")
    );

    let raw = encode_message(&frame, Some([1, 2, 3, 4]));
    stream.write_all(&raw).await.expect("write probe frame");

    let mut dec = MessageDecoder::client(64 * 1024);
    if let Ok(msgs) = dec.push(&resp[header_end..]) {
        for m in msgs {
            if let Message::Close(code, _) = m {
                return code;
            }
        }
    }
    let mut buf = vec![0u8; 4096];
    for _ in 0..4 {
        let Ok(Ok(read)) = tokio::time::timeout(Duration::from_secs(1), stream.read(&mut buf)).await else {
            break;
        };
        if read == 0 {
            break;
        }
        if let Ok(msgs) = dec.push(&buf[..read]) {
            for m in msgs {
                if let Message::Close(code, _) = m {
                    return code;
                }
            }
        }
    }
    None
}

pub fn sqlite_backed_dependency_tracked_reactive_views() {
    let store = Arc::new(Mutex::new(ChordSqliteStore::open_in_memory().expect("in-memory store")));
    let schema = StoreTableSchema::define(
        "notes",
        "items",
        1,
        vec![ColumnSpec::str("id"), ColumnSpec::str("title")],
        vec!["id".into()],
        vec![],
    )
    .expect("schema");
    {
        let s = store.lock().expect("lock");
        s.prepare_tables(std::slice::from_ref(&schema)).expect("prepare");
        let mut row = RowRecord::new();
        row.insert("id".into(), RowValue::str("a"));
        row.insert("title".into(), RowValue::str("first"));
        s.insert_row(&schema, &row).expect("insert");
    }

    let reactor = ChordReactor::new(ReactorConfig::standard());
    let contract =
        ContractDeclaration::local("notes.list", 1, json!({})).with_state("rows", json!({"type": "array"}), json!([]));
    reactor.register_contract(contract);

    let store_ref = store.clone();
    let schema_ref = schema.clone();
    let initial = reactor
        .register_computed_member(
            "notes.list",
            "rows",
            ViewDiffMode::JsonDiff,
            [DependencyKey::Table("notes.items".into())],
            Arc::new(move || {
                let s = store_ref.lock().map_err(|e| e.to_string())?;
                snapshot_store_table(&s, &schema_ref)
            }),
        )
        .expect("register computed");
    assert_eq!(initial.as_array().map(Vec::len), Some(1));

    assert!(
        reactor
            .invalidate_dependency(&DependencyKey::Table("other.table".into()))
            .expect("ok")
            .is_empty()
    );

    {
        let s = store.lock().expect("lock");
        let mut row = RowRecord::new();
        row.insert("id".into(), RowValue::str("b"));
        row.insert("title".into(), RowValue::str("second"));
        s.insert_row(&schema, &row).expect("insert b");
    }
    let updates = reactor
        .invalidate_dependency(&DependencyKey::Table("notes.items".into()))
        .expect("invalidate");
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].revision, 1);
    assert_eq!(updates[0].snapshot.as_array().map(Vec::len), Some(2));
}
