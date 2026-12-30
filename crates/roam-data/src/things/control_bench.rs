//! Performance benchmark for PR-12 control-plane: policy compile + move preview over 2,000 things & 200 requests/pulses.

use super::elevations::SetRoleArgs;
use super::moves::{MoveService, MoveWorkspaceArgs};
use super::policy::{LayerTaken, PolicyStore};
use super::pulses::PulseStore;
use super::requests::{QUESTION_TYPE, RaiseRequestArgs, RequestStore};
use super::world::{PutThingArgs, PutWorkspaceArgs, ThingsWorld};
use roam_core::access::{AtLeast, PartyAtLeast, Rung, TableTick, TickFor, reach_of};
use roam_core::id::{PrincipalId, ThingId, WorkspaceId};
use roam_core::policy_engine::{KindEntry, LayerInput, LayerReadState, MakeRule, PolicyLayer, PolicyMatcher};
use roam_core::ports::access::Role;
use roam_core::world::{Caller, KindDefinition, KindLevel, KindRestrict, Party, RoleSource, SystemRoleKind};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct ControlBenchConfig {
    pub things: usize,
    pub requests: usize,
    pub pulses: usize,
    pub iterations: usize,
}

impl Default for ControlBenchConfig {
    fn default() -> Self {
        Self {
            things: 2_000,
            requests: 100,
            pulses: 100,
            iterations: 30,
        }
    }
}

struct BenchFixture {
    world: ThingsWorld,
    move_args: MoveWorkspaceArgs,
}

fn to_str_err<E: std::fmt::Display>(err: E) -> String {
    err.to_string()
}

fn percentile(sorted: &[f64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * pct).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn register_bench_kinds(world: &ThingsWorld) -> Result<(), String> {
    world
        .register_kind(KindDefinition::build("workspace", 1, KindLevel::Workspace, &[]).map_err(to_str_err)?)
        .map_err(to_str_err)?;
    let ticks = [
        TableTick {
            name: "read".to_owned(),
            tick_for: TickFor::Both,
            at_least: reach_of(Some(&AtLeast::Shared(PartyAtLeast::Rung(Rung::Viewer)))),
            here: false,
            gives: Vec::new(),
        },
        TableTick {
            name: "run".to_owned(),
            tick_for: TickFor::Both,
            at_least: reach_of(Some(&AtLeast::Shared(PartyAtLeast::Rung(Rung::Editor)))),
            here: false,
            gives: vec!["read".to_owned()],
        },
    ];
    let mut tool = KindDefinition::build("bench.tool", 1, KindLevel::Thing, &ticks).map_err(to_str_err)?;
    tool.restrict = KindRestrict::Runs;
    world.register_kind(tool).map_err(to_str_err)?;
    Ok(())
}

fn put_ws(world: &ThingsWorld, id: &WorkspaceId, parent: Option<&WorkspaceId>, name: &str) -> Result<(), String> {
    world
        .put_workspace(PutWorkspaceArgs {
            workspace: id.clone(),
            parent: parent.cloned(),
            name: name.to_owned(),
            kind: "workspace".to_owned(),
            is_session: false,
            private: false,
            shows_things: true,
            opens_with: None,
            origin: None,
        })
        .map_err(to_str_err)
}

fn seed_bench_world(cfg: &ControlBenchConfig) -> Result<BenchFixture, String> {
    let world = ThingsWorld::open_in_memory().map_err(to_str_err)?;
    register_bench_kinds(&world)?;

    let owner = PrincipalId::try_from("person:bench-owner").map_err(to_str_err)?;
    let alice = PrincipalId::try_from("person:bench-alice").map_err(to_str_err)?;
    world.put_person(owner.clone(), "Owner", true).map_err(to_str_err)?;
    world.put_person(alice.clone(), "Alice", false).map_err(to_str_err)?;

    let root = WorkspaceId::try_from("ws-root").map_err(to_str_err)?;
    let src = WorkspaceId::try_from("ws-src").map_err(to_str_err)?;
    let dst = WorkspaceId::try_from("ws-dst").map_err(to_str_err)?;
    let moved = WorkspaceId::try_from("ws-moved").map_err(to_str_err)?;
    put_ws(&world, &root, None, "Root")?;
    put_ws(&world, &src, Some(&root), "Source")?;
    put_ws(&world, &dst, Some(&root), "Dest")?;
    put_ws(&world, &moved, Some(&src), "Moved")?;

    world
        .set_role(SetRoleArgs {
            at: src.as_str().to_owned(),
            party: Party::Person { person: alice },
            role: Role::Editor,
            extras: Vec::new(),
            source: RoleSource::System {
                as_role: SystemRoleKind::Maker,
            },
        })
        .map_err(to_str_err)?;

    seed_things(&world, &[&root, &src, &dst, &moved], cfg.things)?;
    seed_requests(&world, &moved, &owner, cfg.requests)?;
    seed_pulses(&world, &moved, &owner, cfg.pulses)?;
    Ok(BenchFixture {
        world,
        move_args: MoveWorkspaceArgs {
            parent: src,
            workspace: moved,
            to: dst,
            caller: Caller::Person { person: owner },
        },
    })
}

fn seed_things(world: &ThingsWorld, places: &[&WorkspaceId], count: usize) -> Result<(), String> {
    for i in 0..count {
        let thing = ThingId::try_from(format!("thing-ctrl-{i:05}")).map_err(to_str_err)?;
        world
            .put_thing(PutThingArgs {
                thing,
                workspace: places[i % places.len()].clone(),
                kind: "bench.tool".to_owned(),
                name: format!("Tool {i}"),
                fixed: false,
                origin: None,
                seeded: false,
            })
            .map_err(to_str_err)?;
    }
    Ok(())
}

fn seed_requests(
    world: &ThingsWorld,
    workspace: &WorkspaceId,
    owner: &PrincipalId,
    count: usize,
) -> Result<(), String> {
    let store = RequestStore::new(world);
    for i in 0..count {
        let _ = store
            .raise(RaiseRequestArgs {
                workspace: workspace.clone(),
                request_type: QUESTION_TYPE.to_owned(),
                input: json!({ "question": format!("Check {i}?") }),
                why: format!("Bench request {i}"),
                by: Party::Agent {
                    session: workspace.clone(),
                },
                dedup_key: Some(format!("bench-req-{i}")),
                to: Some(vec![owner.clone()]),
                rule: None,
                lifetime_ms: None,
                origin: None,
                now_ms: 1_000 + i as i64,
            })
            .map_err(to_str_err)?;
    }
    Ok(())
}

fn seed_pulses(world: &ThingsWorld, workspace: &WorkspaceId, owner: &PrincipalId, count: usize) -> Result<(), String> {
    let store = PulseStore::new(world);
    for i in 0..count {
        let _ = store
            .record_pulse(
                workspace,
                "bench.tick",
                owner.as_str(),
                &json!({ "idx": i }),
                2_000 + i as i64,
            )
            .map_err(to_str_err)?;
    }
    Ok(())
}

fn bench_layers() -> Vec<LayerTaken> {
    let mut admin_kinds = BTreeMap::new();
    admin_kinds.insert(
        "bench.tool".to_owned(),
        KindEntry {
            make: Some(MakeRule::Kind),
            allow: Some(vec![
                PolicyMatcher::Url {
                    url: "https://api.example.com/v1/".to_owned(),
                },
                PolicyMatcher::Command {
                    command: "cargo".to_owned(),
                    args: None,
                    folder: Some("/srv/work".to_owned()),
                },
            ]),
            deny: Some(vec![PolicyMatcher::Url {
                url: "https://api.example.com/v1/admin".to_owned(),
            }]),
            ..KindEntry::default()
        },
    );
    vec![LayerTaken {
        input: LayerInput {
            layer: PolicyLayer::Admin,
            label: "device policy".to_owned(),
            kinds: admin_kinds,
            unreadable: None,
        },
        state: LayerReadState::Read,
    }]
}

/// Benchmarks policy compile + move preview over 2,000 things and 200 active requests/pulses (`p95 <= 75 ms`).
pub fn run_control_bench(cfg: ControlBenchConfig) -> Result<Value, String> {
    let fixture = seed_bench_world(&cfg)?;
    let mut policy_store = PolicyStore::new(&fixture.world, "/srv/home");
    let move_svc = MoveService::new(&fixture.world);
    let layers = bench_layers();

    let _ = policy_store
        .install_layers(layers.clone(), 1, 10_000)
        .map_err(to_str_err)?;
    let warmup = move_svc
        .preview_move_workspace(&fixture.move_args)
        .map_err(to_str_err)?;

    let mut samples_ms = Vec::with_capacity(cfg.iterations);
    for iter in 0..cfg.iterations {
        fixture.world.invalidate_role_memo();
        let start = Instant::now();
        let _ = policy_store
            .install_layers(layers.clone(), 2 + iter as u64, 20_000 + iter as i64)
            .map_err(to_str_err)?;
        let _ = move_svc
            .preview_move_workspace(&fixture.move_args)
            .map_err(to_str_err)?;
        samples_ms.push(start.elapsed().as_secs_f64() * 1_000.0);
    }

    samples_ms.sort_by(f64::total_cmp);
    let p95 = percentile(&samples_ms, 0.95);
    Ok(json!({
        "things": cfg.things,
        "requests": cfg.requests,
        "pulses": cfg.pulses,
        "lost_things_in_preview": warmup.things.len() + warmup.unseen_things,
        "lost_parties_in_preview": warmup.parties.len() + warmup.unseen_parties,
        "iterations": cfg.iterations,
        "min_ms": samples_ms.first().copied().unwrap_or(0.0),
        "p50_ms": percentile(&samples_ms, 0.50),
        "p95_ms": p95,
        "p99_ms": percentile(&samples_ms, 0.99),
        "max_ms": samples_ms.last().copied().unwrap_or(0.0),
        "gate_p95_cap_ms": 75.0,
        "gate_pass": p95 <= 75.0,
    }))
}
