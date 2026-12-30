use super::{SqliteSentinel, test_temp_dir};
use roam_data::attachments::{
    AllowAllAuthorizer, AttachmentContext, AttachmentId, AttachmentLimits, AttachmentStore, ByteRange, UploadSession,
    sha256_hex,
};
use roam_data::events::{BackpressurePolicy, EventBus, EventBusLimits};
use roam_data::presence::{PresenceKey, PresenceLimits, PresenceRegistry};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9e37_79b9_7f4a_7c15))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }
}

struct InFlightModel {
    session: UploadSession,
    bytes: Vec<u8>,
}

pub fn run_ephemeral_stateful_property_fuzzer() {
    const SEEDS: u64 = 60;
    const OPS_PER_SEED: usize = 250;

    let root = test_temp_dir();
    let sentinel = SqliteSentinel::open(&root.path().join("fuzz_sentinel.sqlite"), "sentinel");

    for seed in 0..SEEDS {
        let mut rng = Rng::new(seed + 1);
        let seed_dir = root.path().join(format!("seed_{seed}"));
        std::fs::create_dir_all(&seed_dir).expect("mkdir seed");

        let presence_limits = PresenceLimits {
            max_entries_per_scope: 8,
            max_ttl_ms: 400,
            max_payload_bytes: 256,
            max_scopes: 4,
        };
        let mut presence = PresenceRegistry::new(presence_limits);
        let mut bus = EventBus::new(EventBusLimits {
            max_queue_per_subscriber: 8,
            max_payload_bytes: 256,
            max_subscribers_per_channel: 16,
            backpressure: if seed % 2 == 0 {
                BackpressurePolicy::DropNewest
            } else {
                BackpressurePolicy::DropOldest
            },
        });
        let store = AttachmentStore::open(
            &seed_dir,
            AttachmentLimits {
                max_bytes: 4_096,
                max_chunk_bytes: 1_024,
                max_concurrent_uploads: 4,
            },
            Arc::new(AllowAllAuthorizer),
        )
        .expect("open store");

        let mut now_ms = 10u64;
        let mut connected_links: BTreeSet<u64> = BTreeSet::new();
        let mut link_subs: HashMap<u64, Vec<(u64, u64)>> = HashMap::new(); // link -> [(sub_id, bound_at)]
        let mut last_seq_seen: HashMap<u64, u64> = HashMap::new(); // sub_id -> last seq
        let mut uploads: Vec<InFlightModel> = Vec::new();
        let mut blobs_model: BTreeMap<AttachmentId, Vec<u8>> = BTreeMap::new();
        let mut referenced: BTreeSet<AttachmentId> = BTreeSet::new();

        for _ in 0..OPS_PER_SEED {
            let link_id = (rng.range(6) + 1) as u64;
            let scope = format!("scope-{}", rng.range(3));
            let cursor = format!("cur-{}", rng.range(3));
            let ctx = AttachmentContext::new(&scope, Some(format!("p-{link_id}")));

            match rng.range(11) {
                0 => {
                    if connected_links.insert(link_id) {
                        let handle = bus.subscribe("ch-main", link_id).expect("sub");
                        link_subs
                            .entry(link_id)
                            .or_default()
                            .push((handle.subscriber_id, handle.bound_at));
                        last_seq_seen.insert(handle.subscriber_id, 0);
                    }
                }
                1 => {
                    if connected_links.remove(&link_id) {
                        let _ = presence.teardown_link(link_id);
                        let _ = bus.teardown_link(link_id);
                        link_subs.remove(&link_id);
                    }
                }
                2 | 3 => {
                    if connected_links.contains(&link_id) {
                        let ttl = ((rng.range(5) + 1) as u64) * 100;
                        let key = PresenceKey::new(&scope, link_id, &cursor);
                        let _ = presence.upsert(key, json!({"t": now_ms}), ttl, None, now_ms);
                    }
                }
                4 => {
                    let key = PresenceKey::new(&scope, link_id, &cursor);
                    let _ = presence.clear(&key);
                }
                5 => {
                    now_ms += ((rng.range(3) + 1) as u64) * 75;
                    let _ = presence.sweep_expired(now_ms);
                }
                6 => {
                    let seq_before = bus.counter();
                    let _ = bus.emit("ch-main", Some(link_id), json!({"n": seq_before + 1}), now_ms);
                    if let Some(subs) = link_subs.get(&link_id) {
                        for &(sub_id, bound_at) in subs {
                            let drained = bus.drain_subscriber(sub_id);
                            let last = last_seq_seen.entry(sub_id).or_insert(0);
                            for frame in drained {
                                assert!(
                                    frame.seq > *last,
                                    "seed {seed}: FIFO violation {} <= {}",
                                    frame.seq,
                                    *last
                                );
                                assert!(
                                    frame.seq > bound_at,
                                    "seed {seed}: historical replay seq {} <= bound_at {}",
                                    frame.seq,
                                    bound_at
                                );
                                *last = frame.seq;
                            }
                        }
                    }
                }
                7 => {
                    if let Ok(session) = store.begin_upload(&ctx, "application/octet-stream", None, None, now_ms) {
                        uploads.push(InFlightModel {
                            session,
                            bytes: Vec::new(),
                        });
                    }
                }
                8 => {
                    if !uploads.is_empty() {
                        let idx = rng.range(uploads.len());
                        let len = if rng.range(8) == 0 {
                            1_200 // intentionally exceeds max_chunk_bytes
                        } else {
                            rng.range(600) + 1
                        };
                        let chunk: Vec<u8> = (0..len).map(|i| ((i + rng.range(251)) & 0xff) as u8).collect();
                        match uploads[idx].session.write_chunk(&chunk) {
                            Ok(_) => uploads[idx].bytes.extend_from_slice(&chunk),
                            Err(_) => {
                                uploads.remove(idx);
                            }
                        }
                    }
                }
                9 => {
                    if !uploads.is_empty() {
                        let idx = rng.range(uploads.len());
                        let item = uploads.remove(idx);
                        if rng.range(4) == 0 {
                            item.session.abort().expect("abort");
                        } else {
                            let (id, meta) = item.session.finalize().expect("finalize");
                            assert_eq!(meta.size_bytes as usize, item.bytes.len());
                            assert_eq!(id.as_str(), sha256_hex(&item.bytes));
                            if rng.range(2) == 0 {
                                referenced.insert(id.clone());
                            }
                            blobs_model.insert(id, item.bytes);
                        }
                    }
                }
                _ => {
                    if rng.range(2) == 0 && !referenced.is_empty() {
                        let id = referenced
                            .iter()
                            .nth(rng.range(referenced.len()))
                            .expect("ref id")
                            .clone();
                        let expected = blobs_model.get(&id).expect("model bytes");
                        if !expected.is_empty() {
                            let start = rng.range(expected.len());
                            let max_len = (expected.len() - start).min(512);
                            let end = start + rng.range(max_len + 1);
                            let got = store
                                .read_range(&ctx, &id, ByteRange::new(start as u64, end as u64))
                                .expect("range read referenced blob");
                            assert_eq!(got, &expected[start..end], "seed {seed}: byte mismatch on range read");
                        }
                    } else {
                        let grace = if rng.range(2) == 0 { 0 } else { 150 };
                        store.gc_orphans(&referenced, now_ms, grace).expect("gc");
                        for id in &referenced {
                            let meta = store.metadata(&ctx, id).expect("referenced blob vanished under GC");
                            let expected = blobs_model.get(id).expect("model");
                            assert_eq!(meta.size_bytes as usize, expected.len());
                        }
                    }
                }
            }

            for link in 1..=6u64 {
                if !connected_links.contains(&link) {
                    assert_eq!(
                        presence.link_cursor_count(link),
                        0,
                        "seed {seed}: disconnected link {link} still owns cursors"
                    );
                }
            }
            for s_idx in 0..3 {
                let sc = format!("scope-{s_idx}");
                for frame in presence.snapshot_scope(&sc, now_ms) {
                    assert!(frame.expires_at_ms > now_ms);
                    assert!(frame.expires_at_ms <= now_ms + presence_limits.max_ttl_ms);
                }
            }
        }

        for item in uploads.drain(..) {
            item.session.abort().expect("final abort");
        }
        assert_eq!(store.active_upload_count(), 0);
        store.gc_orphans(&referenced, now_ms + 10_000, 0).expect("final gc");
        let stored_ids: BTreeSet<AttachmentId> = store.list_ids().expect("list ids").into_iter().collect();
        assert_eq!(
            stored_ids, referenced,
            "seed {seed}: orphan blobs leaked after final GC"
        );

        let staging_left: Vec<_> = std::fs::read_dir(seed_dir.join("staging"))
            .expect("read staging")
            .collect();
        assert!(
            staging_left.is_empty(),
            "seed {seed}: staging files leaked after final GC"
        );
    }

    sentinel.assert_untouched();
}
