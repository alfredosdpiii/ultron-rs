use super::{SqliteSentinel, test_temp_dir};
use roam_core::wire::{PartLimits, WireAddress};
use roam_data::attachments::{AllowAllAuthorizer, AttachmentLimits, AttachmentStore, sha256_hex};
use roam_data::link::WsConfig;
use roam_data::reactor::{
    ChordReactor, EPHEMERAL_CONTRACT_NAME, EPHEMERAL_DEFAULT_SCOPE, ReactorConfig, register_ephemeral_contract,
};
use roam_data::sync::{ChordSyncClient, ChordWsServer, ClientEvent, DeliveredEvent};
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

const METHOD_ATTACHMENT_BEGIN: u64 = 1;
const METHOD_ATTACHMENT_CHUNK: u64 = 2;
const METHOD_ATTACHMENT_FINALIZE: u64 = 4;
const METHOD_ATTACHMENT_READ_RANGE: u64 = 6;
const METHOD_EMIT_SIGNAL: u64 = 7;
const METHOD_PRESENCE_UPSERT: u64 = 9;

async fn connect_and_hold(addr: SocketAddr, fp: &str, suffix: u64) -> ChordSyncClient {
    let inc = format!("01950000-0000-7000-8000-{suffix:012x}");
    let mut client = ChordSyncClient::connect_ws(addr, &WsConfig::chord(), inc, true, PartLimits::default())
        .await
        .expect("connect ws");
    client
        .send_hold(
            1,
            EPHEMERAL_CONTRACT_NAME,
            1,
            fp,
            &json!([]),
            WireAddress {
                kind: "local".to_owned(),
                params: json!({}),
            },
        )
        .await
        .expect("send hold");
    let ev = tokio::time::timeout(Duration::from_secs(5), client.next_event())
        .await
        .expect("bound timeout")
        .expect("bound frame")
        .expect("not closed");
    assert!(matches!(ev, ClientEvent::Bound { hold: 1, .. }));
    client
}

async fn wait_call_result(client: &mut ChordSyncClient, call_id: u64) -> Value {
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), client.next_event())
            .await
            .expect("call timeout")
            .expect("call frame")
            .expect("not closed");
        match ev {
            ClientEvent::Result { call, value } if call == call_id => return value.unwrap_or(Value::Null),
            ClientEvent::Error { call, error } if call == call_id => panic!("call {call} failed: {error:?}"),
            _ => {}
        }
    }
}

async fn wait_call_segments(client: &mut ChordSyncClient, call_id: u64) -> Vec<Vec<u8>> {
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), client.next_event())
            .await
            .expect("seg timeout")
            .expect("seg frame")
            .expect("not closed");
        match ev {
            ClientEvent::ResultSegments { call, segments, .. } if call == call_id => return segments,
            ClientEvent::Error { call, error } if call == call_id => panic!("seg call {call} failed: {error:?}"),
            _ => {}
        }
    }
}

async fn wait_presence_predicate(client: &mut ChordSyncClient, pred: impl Fn(&Value) -> bool) -> Value {
    if let Some(cur) = client.replica_value(1, 0)
        && pred(cur)
    {
        return cur.clone();
    }
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), client.next_event())
            .await
            .expect("presence timeout")
            .expect("presence frame")
            .expect("not closed");
        if let ClientEvent::State { members, .. } | ClientEvent::Bound { members, .. } = ev
            && let Some(val) = members.get(&0)
            && pred(val)
        {
            return val.clone();
        }
    }
}

async fn wait_next_delivered_events(client: &mut ChordSyncClient) -> Vec<DeliveredEvent> {
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), client.next_event())
            .await
            .expect("event timeout")
            .expect("event frame")
            .expect("not closed");
        if let ClientEvent::Events(events) = ev {
            return events;
        }
    }
}

pub fn live_ws_presence_teardown_events_and_binary_attachment() {
    let dir = test_temp_dir();
    let sentinel = SqliteSentinel::open(&dir.path().join("durable_sidecar.sqlite"), "notes");

    let attach_root = dir.path().join("attachments");
    std::fs::create_dir_all(&attach_root).expect("mkdir attachments");
    let store = AttachmentStore::open(
        &attach_root,
        AttachmentLimits {
            max_bytes: 2 * 1024 * 1024,
            max_chunk_bytes: 64 * 1024,
            max_concurrent_uploads: 8,
        },
        Arc::new(AllowAllAuthorizer),
    )
    .expect("open attachment store");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    rt.block_on(async {
        let reactor = ChordReactor::new(ReactorConfig::standard());
        let (contract, service) = register_ephemeral_contract(&reactor, EPHEMERAL_DEFAULT_SCOPE, Some(store));
        let fp = contract.fingerprint();

        let server = ChordWsServer::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            reactor.clone(),
            WsConfig::chord(),
        )
        .await
        .expect("bind ws server");
        let addr = server.local_addr();

        let mut client_a = connect_and_hold(addr, &fp, 1).await;
        let mut client_b = connect_and_hold(addr, &fp, 2).await;

        client_a
            .send_call(
                1,
                1,
                METHOD_PRESENCE_UPSERT,
                Some(&json!({
                    "scope": EPHEMERAL_DEFAULT_SCOPE,
                    "cursor_id": "alice-cursor",
                    "ttl_ms": 30_000,
                    "payload": { "line": 42, "col": 7 },
                })),
            )
            .await
            .expect("upsert presence");
        let _ = wait_call_result(&mut client_a, 1).await;

        let b_presence = wait_presence_predicate(&mut client_b, |v| v.as_object().is_some_and(|m| m.len() == 1)).await;
        let cursor_entry = b_presence.as_object().expect("map").values().next().expect("entry");
        assert_eq!(cursor_entry["cursor_id"], "alice-cursor");
        assert_eq!(cursor_entry["payload"]["line"], 42);

        client_a
            .send_call(
                2,
                1,
                METHOD_EMIT_SIGNAL,
                Some(&json!({ "payload": { "kind": "typing", "user": "alice" }, "at_ms": 1234 })),
            )
            .await
            .expect("emit signal");
        let _ = wait_call_result(&mut client_a, 2).await;
        let b_events = wait_next_delivered_events(&mut client_b).await;
        assert_eq!(b_events.len(), 1);
        assert_eq!(b_events[0].hold, 1);
        assert_eq!(b_events[0].member, 0);
        assert_eq!(b_events[0].at, 1234);
        assert_eq!(b_events[0].value, json!({ "kind": "typing", "user": "alice" }));

        let blob: Vec<u8> = (0..200_000usize).map(|i| ((i * 29 + 3) & 0xff) as u8).collect();
        let expected_sha = sha256_hex(&blob);
        client_a
            .send_call(
                3,
                1,
                METHOD_ATTACHMENT_BEGIN,
                Some(&json!({
                    "scope": EPHEMERAL_DEFAULT_SCOPE,
                    "content_type": "application/octet-stream",
                    "expected_sha256": expected_sha,
                    "declared_size": blob.len() as u64,
                    "now_ms": 10,
                })),
            )
            .await
            .expect("begin attach");
        let begin_res = wait_call_result(&mut client_a, 3).await;
        let upload_id = begin_res["upload_id"].as_str().expect("upload_id").to_owned();

        let mut call_id = 4u64;
        for chunk in blob.chunks(64 * 1024) {
            client_a
                .send_call_with_segments(
                    call_id,
                    1,
                    METHOD_ATTACHMENT_CHUNK,
                    Some(&json!({ "upload_id": upload_id })),
                    vec![chunk.to_vec()],
                )
                .await
                .expect("send chunk");
            let _ = wait_call_result(&mut client_a, call_id).await;
            call_id += 1;
        }
        client_a
            .send_call(
                call_id,
                1,
                METHOD_ATTACHMENT_FINALIZE,
                Some(&json!({ "upload_id": upload_id })),
            )
            .await
            .expect("finalize");
        let fin = wait_call_result(&mut client_a, call_id).await;
        assert_eq!(fin["id"].as_str(), Some(expected_sha.as_str()));
        call_id += 1;

        let mut downloaded = Vec::with_capacity(blob.len());
        let mut off = 0usize;
        let mut b_call = 1u64;
        while off < blob.len() {
            let end = (off + 64 * 1024).min(blob.len());
            client_b
                .send_call(
                    b_call,
                    1,
                    METHOD_ATTACHMENT_READ_RANGE,
                    Some(&json!({
                        "scope": EPHEMERAL_DEFAULT_SCOPE,
                        "id": expected_sha,
                        "start": off as u64,
                        "end": end as u64,
                    })),
                )
                .await
                .expect("read range");
            for seg in wait_call_segments(&mut client_b, b_call).await {
                downloaded.extend_from_slice(&seg);
            }
            off = end;
            b_call += 1;
        }
        assert_eq!(downloaded, blob);
        assert_eq!(sha256_hex(&downloaded), expected_sha);

        client_a
            .send_call(
                call_id,
                1,
                METHOD_ATTACHMENT_BEGIN,
                Some(&json!({ "scope": EPHEMERAL_DEFAULT_SCOPE, "now_ms": 20 })),
            )
            .await
            .expect("begin orphan upload");
        let orphan_up = wait_call_result(&mut client_a, call_id).await["upload_id"]
            .as_str()
            .expect("orphan id")
            .to_owned();
        call_id += 1;
        client_a
            .send_call_with_segments(
                call_id,
                1,
                METHOD_ATTACHMENT_CHUNK,
                Some(&json!({ "upload_id": orphan_up })),
                vec![b"partial-unfinalized".to_vec()],
            )
            .await
            .expect("chunk orphan");
        let _ = wait_call_result(&mut client_a, call_id).await;
        assert_eq!(service.active_uploads(), 1);

        client_a.close();
        drop(client_a);

        let cleared_map =
            wait_presence_predicate(&mut client_b, |v| v.as_object().is_some_and(serde_json::Map::is_empty)).await;
        assert_eq!(cleared_map, json!({}));
        assert_eq!(service.active_uploads(), 0);
        assert!(reactor.presence_snapshot(EPHEMERAL_DEFAULT_SCOPE).is_empty());

        let mut client_c = connect_and_hold(addr, &fp, 3).await;
        client_c.send_ping().await.expect("ping fence");
        let fence = tokio::time::timeout(Duration::from_secs(5), client_c.next_event())
            .await
            .expect("pong timeout")
            .expect("pong frame")
            .expect("not closed");
        assert_eq!(
            fence,
            ClientEvent::Pong,
            "reconnecting client must never replay historical events"
        );

        client_b
            .send_call(
                b_call,
                1,
                METHOD_EMIT_SIGNAL,
                Some(&json!({ "payload": { "kind": "post-reconnect" }, "at_ms": 5555 })),
            )
            .await
            .expect("emit post-reconnect");
        let _ = wait_call_result(&mut client_b, b_call).await;
        let c_ev = wait_next_delivered_events(&mut client_c).await;
        assert_eq!(c_ev.len(), 1);
        assert_eq!(c_ev[0].value, json!({ "kind": "post-reconnect" }));

        client_b.close();
        client_c.close();
        server.shutdown().await;
    });

    sentinel.assert_untouched();
}
