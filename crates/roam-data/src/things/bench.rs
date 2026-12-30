use super::elevations::SetRoleArgs;
use super::world::{PutThingArgs, PutWorkspaceArgs, ThingsWorld};
use crate::reactor::{ChordReactor, ContractDeclaration, ReactorConfig};
use roam_core::access::{AtLeast, PartyAtLeast, Rung, TableTick, TickFor, reach_of};
use roam_core::id::{PrincipalId, ThingId, WorkspaceId};
use roam_core::ports::access::Role;
use roam_core::world::{Caller, GroupId, KindDefinition, KindLevel, ManagedBy, Party, RoleSource, SystemRoleKind};
use serde_json::{Value, json};
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct AccessBenchConfig {
    pub depth: usize,
    pub groups: usize,
    pub things: usize,
    pub iterations: usize,
}

impl Default for AccessBenchConfig {
    fn default() -> Self {
        Self {
            depth: 12,
            groups: 100,
            things: 10_000,
            iterations: 30,
        }
    }
}

fn percentile(sorted: &[f64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * pct).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn build_note_kind() -> Result<KindDefinition, String> {
    let ticks = vec![
        TableTick {
            name: "read".to_owned(),
            tick_for: TickFor::Both,
            at_least: reach_of(Some(&AtLeast::Shared(PartyAtLeast::Rung(Rung::Viewer)))),
            here: false,
            gives: Vec::new(),
        },
        TableTick {
            name: "write".to_owned(),
            tick_for: TickFor::Both,
            at_least: reach_of(Some(&AtLeast::Shared(PartyAtLeast::Rung(Rung::Participant)))),
            here: false,
            gives: vec!["read".to_owned()],
        },
        TableTick {
            name: "configure".to_owned(),
            tick_for: TickFor::Both,
            at_least: reach_of(Some(&AtLeast::Shared(PartyAtLeast::Rung(Rung::Editor)))),
            here: false,
            gives: vec!["write".to_owned()],
        },
    ];
    KindDefinition::build("bench.note", 1, KindLevel::Thing, &ticks).map_err(|err| err.to_string())
}

/// Benchmarks permission + effective list resolution for `depth`, `groups`, and `things` via a live reactor trace.
pub fn run_access_bench(cfg: AccessBenchConfig) -> Result<Value, String> {
    let world = ThingsWorld::open_in_memory().map_err(|err| err.to_string())?;
    world.register_kind(build_note_kind()?).map_err(|err| err.to_string())?;

    let person = PrincipalId::try_from("person:bench-user").map_err(|err| err.to_string())?;
    world
        .put_person(person.clone(), "Bench User", false)
        .map_err(|err| err.to_string())?;

    let mut workspaces: Vec<WorkspaceId> = Vec::with_capacity(cfg.depth);
    for level in 0..cfg.depth {
        let ws = WorkspaceId::try_from(format!("ws-{level}")).map_err(|err| err.to_string())?;
        let parent = if level == 0 {
            None
        } else {
            Some(workspaces[level - 1].clone())
        };
        world
            .put_workspace(PutWorkspaceArgs {
                workspace: ws.clone(),
                parent,
                name: format!("Level {level}"),
                kind: "workspace".to_owned(),
                is_session: level + 1 == cfg.depth,
                private: false,
                shows_things: true,
                opens_with: None,
                origin: None,
            })
            .map_err(|err| err.to_string())?;
        workspaces.push(ws);
    }

    for g in 0..cfg.groups {
        let gid = GroupId::try_from(format!("grp-{g}")).map_err(|err| err.to_string())?;
        world
            .put_group(gid.clone(), format!("Group {g}"), ManagedBy::People)
            .map_err(|err| err.to_string())?;
        world.add_group_member(&gid, &person).map_err(|err| err.to_string())?;
        let ws = &workspaces[g % workspaces.len()];
        let role = match g % 4 {
            0 => Role::Viewer,
            1 => Role::Participant,
            2 => Role::Editor,
            _ => Role::Viewer,
        };
        world
            .set_role(SetRoleArgs {
                at: ws.as_str().to_owned(),
                party: Party::Group { group: gid },
                role,
                extras: Vec::new(),
                source: RoleSource::System {
                    as_role: SystemRoleKind::Maker,
                },
            })
            .map_err(|err| err.to_string())?;
    }

    for i in 0..cfg.things {
        let ws = &workspaces[i % workspaces.len()];
        let thing = ThingId::try_from(format!("thing-{i:05}")).map_err(|err| err.to_string())?;
        world
            .put_thing(PutThingArgs {
                thing,
                workspace: ws.clone(),
                kind: "bench.note".to_owned(),
                name: format!("Note {i}"),
                fixed: false,
                origin: None,
                seeded: false,
            })
            .map_err(|err| err.to_string())?;
    }

    let reactor = ChordReactor::new(ReactorConfig::standard());
    let contract = ContractDeclaration::remote("bench.effective_list", 1, json!({})).with_state(
        "effective",
        json!({ "type": "array" }),
        json!([]),
    );
    reactor.register_contract(contract);

    let leaf = &workspaces[cfg.depth - 1];
    let caller = Caller::Person { person };

    // Warmup once so memos and allocator settle.
    let warmup_list = world.effective_things(&caller, leaf);
    let visible_count = warmup_list.len();

    let mut samples_ms = Vec::with_capacity(cfg.iterations);
    for iter in 0..cfg.iterations {
        world.invalidate_role_memo();
        let start = Instant::now();
        let role = world.role_at(&caller, leaf);
        let list = world.effective_things(&caller, leaf);
        reactor.set_member_value(
            "bench.effective_list",
            "effective",
            json!({
                "iter": iter,
                "role": role.role.as_str(),
                "count": list.len(),
            }),
        );
        samples_ms.push(start.elapsed().as_secs_f64() * 1_000.0);
    }

    samples_ms.sort_by(f64::total_cmp);
    let p50 = percentile(&samples_ms, 0.50);
    let p95 = percentile(&samples_ms, 0.95);
    let p99 = percentile(&samples_ms, 0.99);
    let min_ms = samples_ms.first().copied().unwrap_or(0.0);
    let max_ms = samples_ms.last().copied().unwrap_or(0.0);

    Ok(json!({
        "depth": cfg.depth,
        "groups": cfg.groups,
        "things": cfg.things,
        "visible_things": visible_count,
        "iterations": cfg.iterations,
        "min_ms": min_ms,
        "p50_ms": p50,
        "p95_ms": p95,
        "p99_ms": p99,
        "max_ms": max_ms,
        "gate_p95_cap_ms": 50.0,
        "gate_pass": p95 <= 50.0,
    }))
}
