//! Deterministic stateful property fuzzer (>=15,000 ops across 60 seeds) verifying
//! `NoDeltaBeforeSnapshot`, `ContiguousOrReset`, `BoundedQueues`, ordered edits, compression, and convergence.

use chord_delta::{
    Decoder, Encoder, OrderDirection, OrderedSpec, PendingOps, PendingTake, apply_immutable, validate_wire_ops,
};
use roam_core::wire::PartLimits;
use roam_data::link::compression::{RawDeflateCompression, open_part_json, origin_part_value};
use roam_data::view::{DeltaLookup, DependencyKey, RetentionPolicy, ViewDiffMode, ViewEngine};
use serde_json::{Map, Value, json};
use std::collections::VecDeque;

const SEEDS: u64 = 60;
const OPS_PER_SEED: usize = 260; // 60 * 260 = 15,600 operations (>= 12,500)
const SUBSCRIBERS: usize = 4;
const MAX_QUEUE: usize = 4;

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

enum WireFrameSim {
    Snapshot {
        rev: u64,
        value: Value,
    },
    Delta {
        from_rev: u64,
        to_rev: u64,
        wire_ops: Vec<Value>,
    },
}

struct SimSub {
    subscribed: bool,
    snapshot_sent: bool,
    paused: bool,
    server_cursor: u64,
    client_rev: u64,
    client_has_snapshot: bool,
    encoder: Encoder,
    decoder: Decoder,
    replica: Value,
    queue: VecDeque<WireFrameSim>,
    force_resnapshot: bool,
    resnapshots: u64,
}

impl SimSub {
    fn new() -> Self {
        Self {
            subscribed: false,
            snapshot_sent: false,
            paused: false,
            server_cursor: 0,
            client_rev: 0,
            client_has_snapshot: false,
            encoder: Encoder::default(),
            decoder: Decoder::default(),
            replica: Value::Null,
            queue: VecDeque::new(),
            force_resnapshot: false,
            resnapshots: 0,
        }
    }
}

pub fn run_chord_reactor_property_fuzzer() {
    let mut total_ops = 0usize;
    let mut total_resnapshots = 0u64;
    let mut total_compressed = 0u64;

    for seed in 1..=SEEDS {
        let (ops, resnaps, comp_hits) = run_one_seed(seed);
        total_ops += ops;
        total_resnapshots += resnaps;
        total_compressed += comp_hits;
    }

    assert!(total_ops >= 15_000, "executed {total_ops} ops, expected >= 15,000");
    assert!(
        total_resnapshots > 0,
        "fuzzer must exercise retention-gap & queue-overflow resnapshots"
    );
    assert!(
        total_compressed > 0,
        "fuzzer must exercise >16 KiB raw-deflate part compression"
    );
}

fn run_one_seed(seed: u64) -> (usize, u64, u64) {
    let mut rng = XorShift64(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x5bf0_3635_a123_4567);
    let use_ordered = seed % 3 == 0;
    let retention_cap = 3 + rng.range(5);
    let mut engine = ViewEngine::new(RetentionPolicy::with_limits(retention_cap, 256 * 1024));
    let ordered_spec = OrderedSpec::new(
        vec!["id".into()],
        vec!["rank".into()],
        if seed % 2 == 0 {
            OrderDirection::Asc
        } else {
            OrderDirection::Desc
        },
    );
    let initial = if use_ordered {
        json!([])
    } else {
        json!({"counter": 0, "log": "", "items": []})
    };
    let mode = if use_ordered {
        ViewDiffMode::Ordered(ordered_spec)
    } else {
        ViewDiffMode::JsonDiff
    };
    engine.register_state_view("v", initial, mode, [DependencyKey::State("v".into())]);

    let mut subs: Vec<SimSub> = (0..SUBSCRIBERS).map(|_| SimSub::new()).collect();
    let comp = RawDeflateCompression;
    let mut compressed_count = 0u64;

    for step in 0..OPS_PER_SEED {
        let action = rng.range(100);
        if action < 42 {
            if use_ordered {
                mutate_ordered_view(&mut engine, &mut rng);
            } else {
                mutate_json_view(&mut engine, &mut rng, step % 47 == 0);
            }
            enqueue_updates(&engine, &mut subs, &comp, &mut compressed_count);
        } else if action < 62 {
            let idx = rng.range(SUBSCRIBERS);
            toggle_subscription(&engine, &mut subs[idx]);
        } else if action < 76 {
            let idx = rng.range(SUBSCRIBERS);
            subs[idx].paused = !subs[idx].paused;
            if !subs[idx].paused {
                enqueue_updates(&engine, &mut subs, &comp, &mut compressed_count);
            }
        } else {
            let idx = rng.range(SUBSCRIBERS);
            deliver_one(&mut subs[idx]);
        }
        assert_queue_bounds(&subs);
    }

    // Final convergence check: unpause all subscribed clients, flush, drain, assert identical to ground truth!
    for sub in &mut subs {
        sub.paused = false;
    }
    enqueue_updates(&engine, &mut subs, &comp, &mut compressed_count);
    for sub in &mut subs {
        while !sub.queue.is_empty() {
            deliver_one(sub);
        }
        if sub.subscribed {
            let (truth_rev, truth_val) = engine.snapshot("v").expect("snap");
            assert!(sub.client_has_snapshot);
            assert_eq!(sub.client_rev, truth_rev, "seed {seed}: final revision mismatch");
            assert_eq!(sub.replica, truth_val, "seed {seed}: final replica value mismatch");
        }
    }

    let resnaps: u64 = subs.iter().map(|s| s.resnapshots).sum();
    (OPS_PER_SEED, resnaps, compressed_count)
}

fn mutate_json_view(engine: &mut ViewEngine, rng: &mut XorShift64, big_payload: bool) {
    let kind = rng.range(4);
    engine.mutate_value("v", |root| {
        let Some(obj) = root.as_object_mut() else {
            return;
        };
        if big_payload {
            obj.insert("blob".into(), Value::String("big-delta-chunk-".repeat(1200)));
            return;
        }
        match kind {
            0 => {
                let c = obj.get("counter").and_then(Value::as_u64).unwrap_or(0) + 1;
                obj.insert("counter".into(), Value::from(c));
                obj.remove("blob");
            }
            1 => {
                let mut log = obj.get("log").and_then(Value::as_str).unwrap_or("").to_owned();
                log.push_str(&format!("e{};", rng.range(99)));
                if log.len() > 200 {
                    log = log[log.len() - 64..].to_owned();
                }
                obj.insert("log".into(), Value::String(log));
            }
            2 => {
                let items = obj
                    .entry("items")
                    .or_insert_with(|| Value::Array(Vec::new()))
                    .as_array_mut()
                    .expect("items array");
                if items.len() > 6 && rng.range(2) == 0 {
                    let rm = rng.range(items.len());
                    items.remove(rm);
                } else {
                    items.push(json!({"k": rng.range(50)}));
                }
            }
            _ => {
                let key = format!("f{}", rng.range(4));
                if rng.range(3) == 0 {
                    obj.remove(&key);
                } else {
                    obj.insert(key, json!(rng.range(1000)));
                }
            }
        }
    });
}

fn mutate_ordered_view(engine: &mut ViewEngine, rng: &mut XorShift64) {
    engine.mutate_value("v", |root| {
        let Some(rows) = root.as_array_mut() else {
            return;
        };
        let id = format!("r{}", rng.range(8));
        if let Some(pos) = rows
            .iter()
            .position(|r| r.get("id").and_then(Value::as_str) == Some(id.as_str()))
        {
            if rng.range(2) == 0 {
                rows.remove(pos);
            } else {
                let mut map = Map::new();
                map.insert("id".into(), Value::String(id));
                map.insert("rank".into(), Value::from(rng.range(20) as i64));
                map.insert("tag".into(), Value::String(format!("t{}", rng.range(50))));
                rows[pos] = Value::Object(map);
            }
        } else {
            let mut map = Map::new();
            map.insert("id".into(), Value::String(id));
            map.insert("rank".into(), Value::from(rng.range(20) as i64));
            map.insert("tag".into(), Value::String(format!("t{}", rng.range(50))));
            rows.push(Value::Object(map));
        }
    });
}

fn toggle_subscription(engine: &ViewEngine, sub: &mut SimSub) {
    if sub.subscribed {
        sub.subscribed = false;
        sub.snapshot_sent = false;
        sub.queue.clear();
        sub.force_resnapshot = false;
        return;
    }
    let (rev, val) = engine.snapshot("v").expect("snap");
    sub.subscribed = true;
    sub.snapshot_sent = true;
    sub.server_cursor = rev;
    sub.encoder = Encoder::default();
    sub.queue.clear();
    sub.force_resnapshot = false;
    sub.queue.push_back(WireFrameSim::Snapshot { rev, value: val });
}

fn enqueue_updates(engine: &ViewEngine, subs: &mut [SimSub], comp: &RawDeflateCompression, compressed_count: &mut u64) {
    let (cur_rev, cur_val) = engine.snapshot("v").expect("snap");
    for sub in subs {
        if !sub.subscribed || !sub.snapshot_sent || sub.paused {
            continue;
        }
        if sub.queue.len() >= MAX_QUEUE {
            sub.queue.clear();
            sub.force_resnapshot = true;
        }
        if sub.force_resnapshot {
            push_resnapshot(sub, cur_rev, &cur_val, comp, compressed_count);
            continue;
        }
        match engine.delta_since("v", sub.server_cursor).expect("lookup") {
            DeltaLookup::UpToDate { .. } => {}
            DeltaLookup::RetentionGap { .. } => {
                push_resnapshot(sub, cur_rev, &cur_val, comp, compressed_count);
            }
            DeltaLookup::Contiguous {
                from_rev,
                to_rev,
                batches,
            } => {
                let mut folded = PendingOps::new();
                for (_, ops) in batches {
                    folded.push(&ops);
                }
                match folded.take() {
                    PendingTake::Replace => push_resnapshot(sub, cur_rev, &cur_val, comp, compressed_count),
                    PendingTake::Ops(ops) if !ops.is_empty() => {
                        let wire_ops = sub.encoder.encode(&ops);
                        validate_wire_ops(&wire_ops).expect("encoded wire ops valid");
                        let wire_json = Value::Array(wire_ops.clone());
                        let part = origin_part_value(&wire_json, Some(comp)).expect("origin_part");
                        if part.is_deflated() {
                            *compressed_count += 1;
                        }
                        let roundtrip = open_part_json(&part, PartLimits::default(), comp).expect("open_part");
                        assert_eq!(roundtrip, wire_json);
                        sub.server_cursor = to_rev;
                        sub.queue.push_back(WireFrameSim::Delta {
                            from_rev,
                            to_rev,
                            wire_ops,
                        });
                    }
                    PendingTake::Ops(_) => {
                        sub.server_cursor = to_rev;
                    }
                }
            }
        }
    }
}

fn push_resnapshot(
    sub: &mut SimSub,
    cur_rev: u64,
    cur_val: &Value,
    comp: &RawDeflateCompression,
    compressed_count: &mut u64,
) {
    let part = origin_part_value(cur_val, Some(comp)).expect("origin_part snap");
    if part.is_deflated() {
        *compressed_count += 1;
    }
    let decoded = open_part_json(&part, PartLimits::default(), comp).expect("open_part snap");
    assert_eq!(&decoded, cur_val);
    sub.queue.clear();
    sub.encoder = Encoder::default();
    sub.server_cursor = cur_rev;
    sub.force_resnapshot = false;
    sub.resnapshots += 1;
    sub.queue.push_back(WireFrameSim::Snapshot {
        rev: cur_rev,
        value: decoded,
    });
}

fn deliver_one(sub: &mut SimSub) {
    if !sub.subscribed || sub.paused {
        return;
    }
    let Some(frame) = sub.queue.pop_front() else {
        return;
    };
    match frame {
        WireFrameSim::Snapshot { rev, value } => {
            sub.decoder = Decoder::default();
            sub.replica = value;
            sub.client_rev = rev;
            sub.client_has_snapshot = true;
        }
        WireFrameSim::Delta {
            from_rev,
            to_rev,
            wire_ops,
        } => {
            assert!(sub.client_has_snapshot, "NoDeltaBeforeSnapshot violated!");
            assert_eq!(from_rev, sub.client_rev, "ContiguousOrReset violated!");
            let decoded = sub.decoder.decode(&wire_ops).expect("decode delta");
            sub.replica = apply_immutable(&sub.replica, &decoded).expect("apply delta");
            sub.client_rev = to_rev;
        }
    }
}

fn assert_queue_bounds(subs: &[SimSub]) {
    for sub in subs {
        assert!(sub.queue.len() <= MAX_QUEUE, "BoundedQueues violated!");
    }
}
