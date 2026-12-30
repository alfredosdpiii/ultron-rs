use super::{SqliteSentinel, test_temp_dir};
use roam_data::events::{BackpressurePolicy, EventBus, EventBusLimits, EventError};
use roam_data::presence::{
    PresenceChange, PresenceClearReason, PresenceEntry, PresenceError, PresenceKey, PresenceLimits, PresenceRegistry,
};
use serde_json::json;

pub fn presence_ttl_teardown_caps_and_zero_sqlite_writes() {
    let dir = test_temp_dir();
    let sentinel = SqliteSentinel::open(&dir.path().join("ephemeral_zero_writes.sqlite"), "items");

    let limits = PresenceLimits {
        max_entries_per_scope: 2,
        max_ttl_ms: 5_000,
        max_payload_bytes: 256,
        max_scopes: 2,
    };
    let mut reg = PresenceRegistry::new(limits);
    let mut sub_rx = reg.subscribe("room-a", 99, 16);

    assert!(matches!(
        reg.upsert(PresenceKey::new("room-a", 1, "c1"), json!({}), 0, None, 100),
        Err(PresenceError::InvalidTtl { .. })
    ));
    assert!(matches!(
        reg.upsert(PresenceKey::new("room-a", 1, "c1"), json!({}), 5_001, None, 100),
        Err(PresenceError::InvalidTtl { .. })
    ));
    assert!(matches!(
        reg.upsert(
            PresenceKey::new("room-a", 1, "c1"),
            json!({"blob": "x".repeat(400)}),
            1_000,
            None,
            100
        ),
        Err(PresenceError::PayloadTooLarge { .. })
    ));

    let entry1 = PresenceEntry {
        params: json!({"room": "a"}),
        principal: Some(json!({"user": "alice"})),
        incarnation: "01950000-0000-7000-8000-000000000001".to_owned(),
    };
    let entry2 = PresenceEntry {
        params: json!({"room": "a"}),
        principal: Some(json!({"user": "bob"})),
        incarnation: "01950000-0000-7000-8000-000000000002".to_owned(),
    };
    reg.upsert(
        PresenceKey::new("room-a", 1, "c1"),
        json!({"x": 10}),
        1_000,
        Some(entry1.clone()),
        100,
    )
    .expect("upsert link 1");
    reg.upsert(
        PresenceKey::new("room-a", 2, "c2"),
        json!({"x": 20}),
        3_000,
        Some(entry2.clone()),
        100,
    )
    .expect("upsert link 2");

    assert!(matches!(
        reg.upsert(PresenceKey::new("room-a", 3, "c3"), json!({"x": 30}), 1_000, None, 500),
        Err(PresenceError::ScopeCapacityExceeded { .. })
    ));
    assert_eq!(reg.references_snapshot("room-a", 500), vec![entry1, entry2]);

    reg.upsert(
        PresenceKey::new("room-a", 3, "c3"),
        json!({"x": 30}),
        2_000,
        None,
        1_100,
    )
    .expect("upsert after expiry reclaims slot");
    let snap = reg.snapshot_scope("room-a", 1_100);
    assert_eq!(snap.len(), 2);
    assert!(snap.iter().all(|f| f.cursor_id != "c1"));

    let cleared = reg.teardown_link(2);
    assert_eq!(cleared.len(), 1);
    assert!(matches!(
        &cleared[0],
        PresenceChange::Cleared {
            key,
            reason: PresenceClearReason::Disconnect
        } if key.link_id == 2 && key.cursor_id == "c2"
    ));
    assert_eq!(reg.link_cursor_count(2), 0);

    let mut observed = Vec::new();
    while let Ok(ch) = sub_rx.try_recv() {
        observed.push(ch);
    }
    assert!(observed.iter().any(|c| matches!(
        c,
        PresenceChange::Cleared {
            reason: PresenceClearReason::Expired,
            ..
        }
    )));
    assert!(observed.iter().any(|c| matches!(
        c,
        PresenceChange::Cleared {
            reason: PresenceClearReason::Disconnect,
            ..
        }
    )));

    let exp = reg.sweep_expired(3_100);
    assert_eq!(exp.len(), 1);
    assert!(reg.is_empty());

    sentinel.assert_untouched();
}

pub fn event_bus_fifo_bound_at_gating_and_backpressure() {
    let mut bus = EventBus::new(EventBusLimits {
        max_queue_per_subscriber: 3,
        max_payload_bytes: 512,
        max_subscribers_per_channel: 4,
        backpressure: BackpressurePolicy::DropNewest,
    });

    assert!(matches!(
        bus.emit("chat", Some(1), json!({"msg": "a".repeat(600)}), 10),
        Err(EventError::PayloadTooLarge { .. })
    ));

    let sub_early = bus.subscribe("chat", 1).expect("sub early");
    assert_eq!(sub_early.bound_at, 0);

    let f1 = bus.queue_emit("chat", Some(1), json!({"n": 1}), 100).expect("q1");
    let sub_mid = bus.subscribe("chat", 2).expect("sub mid");
    assert_eq!(sub_mid.bound_at, 1);
    let f2 = bus.queue_emit("chat", Some(1), json!({"n": 2}), 101).expect("q2");
    assert_eq!((f1.seq, f2.seq), (1, 2));

    let touched = bus.flush();
    assert_eq!(touched, vec![1, 2]);

    let early_frames = bus.drain_subscriber(sub_early.subscriber_id);
    let mid_frames = bus.drain_subscriber(sub_mid.subscriber_id);
    assert_eq!(early_frames.len(), 2);
    assert_eq!(early_frames[0].seq, 1);
    assert_eq!(early_frames[1].seq, 2);
    assert_eq!(mid_frames.len(), 1);
    assert_eq!(mid_frames[0].seq, 2);
    assert_eq!(bus.stats().skipped_bound_at, 1);

    for i in 3..=7 {
        bus.emit("chat", Some(1), json!({"n": i}), 200 + i).expect("emit burst");
    }
    let stats_mid = bus.subscriber_stats(sub_mid.subscriber_id).expect("stats mid");
    assert_eq!(stats_mid.queued, 3);
    assert_eq!(stats_mid.dropped_backpressure, 2);
    let drained: Vec<u64> = bus
        .drain_subscriber(sub_mid.subscriber_id)
        .into_iter()
        .map(|f| f.seq)
        .collect();
    assert_eq!(drained, vec![3, 4, 5]);

    assert_eq!(bus.teardown_link(2), 1);
    let sub_reconnected = bus.subscribe("chat", 2).expect("reconnect");
    assert!(bus.drain_subscriber(sub_reconnected.subscriber_id).is_empty());

    let mut oldest_bus = EventBus::new(EventBusLimits {
        max_queue_per_subscriber: 2,
        max_payload_bytes: 512,
        max_subscribers_per_channel: 4,
        backpressure: BackpressurePolicy::DropOldest,
    });
    let sub = oldest_bus.subscribe("telemetry", 10).expect("sub oldest");
    for i in 1..=5 {
        oldest_bus.emit("telemetry", None, json!({"tick": i}), i).expect("emit");
    }
    let got: Vec<u64> = oldest_bus
        .drain_subscriber(sub.subscriber_id)
        .into_iter()
        .map(|f| f.seq)
        .collect();
    assert_eq!(got, vec![4, 5]);
    assert_eq!(
        oldest_bus
            .subscriber_stats(sub.subscriber_id)
            .expect("s")
            .dropped_backpressure,
        3
    );
}
