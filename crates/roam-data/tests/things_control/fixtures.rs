use super::{group, person, put_role, put_session, put_thing, put_ws, register_standard_kinds, thing, ws};
use roam_core::access::Rung;
use roam_core::id::{PrincipalId, ThingId, WorkspaceId};
use roam_core::policy_engine::ValueFieldSchema;
use roam_core::policy_engine::{KindEntry, LayerInput, PolicyLayer};
use roam_core::ports::access::Role;
use roam_core::world::{ManagedBy, Party};
use roam_data::things::requests::{
    ASK_ELEVATION_TYPE, ObjectFormSchema, QUESTION_TYPE, RaiseRequestArgs, RaiseSessionArgs, RequestOrigin,
    RequestRule, RequestTally, RequestTallyVisibility, RequestTypeDef,
};
use roam_data::things::{PutWorkspaceArgs, ThingsWorld};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

pub struct ReqFixture {
    pub world: ThingsWorld,
    pub root: WorkspaceId,
    pub projects: WorkspaceId,
    pub release: WorkspaceId,
    pub ops: WorkspaceId,
    pub session: WorkspaceId,
    pub owner: PrincipalId,
    pub ada: PrincipalId,
    pub bo: PrincipalId,
    pub cy: PrincipalId,
    pub viewer: PrincipalId,
}

pub fn setup_req_world() -> ReqFixture {
    let world = ThingsWorld::open_in_memory().expect("open memory world");
    register_standard_kinds(&world);

    let owner = person("person:owner");
    let ada = person("person:ada");
    let bo = person("person:bo");
    let cy = person("person:cy");
    let viewer = person("person:viewer");
    world.put_person(owner.clone(), "Owner", true).expect("put owner");
    world.put_person(ada.clone(), "Ada", false).expect("put ada");
    world.put_person(bo.clone(), "Bo", false).expect("put bo");
    world.put_person(cy.clone(), "Cy", false).expect("put cy");
    world.put_person(viewer.clone(), "Viewer", false).expect("put viewer");

    let root = ws("ws-pi");
    let projects = ws("ws-projects");
    let release = ws("ws-release");
    let ops = ws("ws-ops");
    let session = ws("ws-session");
    put_ws(&world, &root, None, "Pi");
    put_ws(&world, &projects, Some(&root), "Projects");
    put_ws(&world, &release, Some(&projects), "Release");
    put_ws(&world, &ops, Some(&root), "Ops");
    put_session(&world, &session, &release, "Session");

    for p in [&ada, &bo, &cy] {
        put_role(
            &world,
            release.as_str(),
            Party::Person { person: p.clone() },
            Role::Participant,
        );
    }
    put_role(
        &world,
        release.as_str(),
        Party::Person { person: viewer.clone() },
        Role::Viewer,
    );

    ReqFixture {
        world,
        root,
        projects,
        release,
        ops,
        session,
        owner,
        ada,
        bo,
        cy,
        viewer,
    }
}

pub fn question_args(workspace: &WorkspaceId, by: Party, now_ms: i64) -> RaiseRequestArgs {
    RaiseRequestArgs {
        workspace: workspace.clone(),
        request_type: QUESTION_TYPE.to_owned(),
        input: json!({ "question": "Ship now?", "choices": ["Yes", "No", "Later"] }),
        why: "Release readiness".to_owned(),
        by,
        dedup_key: None,
        to: None,
        rule: None,
        lifetime_ms: None,
        origin: None,
        now_ms,
    }
}

pub fn make_origin(conv: &str, call: &str) -> RequestOrigin {
    RequestOrigin {
        conversation: conv.to_owned(),
        tool_call: Some(call.to_owned()),
        task: None,
    }
}

pub fn elevation_ask(
    session: &WorkspaceId,
    workspace: &WorkspaceId,
    why: &str,
    inv: &str,
    conv: &str,
    call: &str,
    now_ms: i64,
) -> RaiseSessionArgs {
    RaiseSessionArgs {
        session: session.clone(),
        workspace: Some(workspace.clone()),
        request_type: ASK_ELEVATION_TYPE.to_owned(),
        input: json!({}),
        why: why.to_owned(),
        invocation: inv.to_owned(),
        origin: make_origin(conv, call),
        to: None,
        lifetime_ms: Some(5_000),
        now_ms,
    }
}

pub fn approval_type_def() -> RequestTypeDef {
    let mut props = BTreeMap::new();
    props.insert(
        "note".to_owned(),
        ValueFieldSchema::String {
            min_len: Some(1),
            max_len: Some(20),
        },
    );
    RequestTypeDef {
        name: "test.approval".to_owned(),
        version: 1,
        input_schema: ObjectFormSchema::strict(props.clone(), vec!["note".to_owned()]),
        answer_schema: ObjectFormSchema::strict(props, vec!["note".to_owned()]),
        at_least: Rung::Participant,
        default_rule: RequestRule::First,
        tally: RequestTallyVisibility::Counts,
        worker_raise: false,
        agents_only: false,
        lifetime_ms: 10_000,
        notice: true,
        validate_answer: None,
        custom_rule: None,
    }
}

pub fn custom_expiry_type_def() -> RequestTypeDef {
    RequestTypeDef {
        name: "test.custom_exp".to_owned(),
        version: 1,
        input_schema: ObjectFormSchema::open(),
        answer_schema: ObjectFormSchema::open(),
        at_least: Rung::Participant,
        default_rule: RequestRule::Custom,
        tally: RequestTallyVisibility::Full,
        worker_raise: false,
        agents_only: false,
        lifetime_ms: 5_000,
        notice: true,
        validate_answer: None,
        custom_rule: Some(Arc::new(|_input, tally: &RequestTally| {
            if tally.expired && !tally.responses.is_empty() {
                Some(json!({ "final_votes": tally.responses.len() }))
            } else {
                None
            }
        })),
    }
}

pub fn layer_input(layer: PolicyLayer, label: &str, kinds: BTreeMap<String, KindEntry>) -> LayerInput {
    LayerInput {
        layer,
        label: label.to_owned(),
        kinds,
        unreadable: None,
    }
}

pub struct MoveFixture {
    pub world: ThingsWorld,
    pub owner: PrincipalId,
    pub alice: PrincipalId,
    pub bob: PrincipalId,
    pub grouped: PrincipalId,
    pub src: WorkspaceId,
    pub dst: WorkspaceId,
    pub moved: WorkspaceId,
    pub child: WorkspaceId,
    pub leaf: WorkspaceId,
    pub t_lost: ThingId,
    pub t_fixed: ThingId,
}

pub fn setup_move_world() -> MoveFixture {
    let world = ThingsWorld::open_in_memory().expect("open world");
    register_standard_kinds(&world);

    let owner = person("person:owner");
    let alice = person("person:alice");
    let bob = person("person:bob");
    let grouped = person("person:grouped");
    world.put_person(owner.clone(), "Owner", true).expect("owner");
    world.put_person(alice.clone(), "Alice", false).expect("alice");
    world.put_person(bob.clone(), "Bob", false).expect("bob");
    world.put_person(grouped.clone(), "Grouped", false).expect("grouped");

    let root = ws("ws-root");
    let src = ws("ws-src");
    let dst = ws("ws-dst");
    let moved = ws("ws-moved");
    let child = ws("ws-child");
    let leaf = ws("ws-leaf");
    put_ws(&world, &root, None, "Root");
    put_ws(&world, &src, Some(&root), "Src");
    put_ws(&world, &dst, Some(&root), "Dst");
    put_ws(&world, &moved, Some(&src), "Moved");
    put_ws(&world, &child, Some(&moved), "Child");
    world
        .put_workspace(PutWorkspaceArgs {
            workspace: leaf.clone(),
            parent: Some(root),
            name: "Leaf".to_owned(),
            kind: "test.leaf".to_owned(),
            is_session: false,
            private: false,
            shows_things: true,
            opens_with: None,
            origin: None,
        })
        .expect("put leaf");

    put_role(
        &world,
        src.as_str(),
        Party::Person { person: alice.clone() },
        Role::Editor,
    );
    put_role(
        &world,
        dst.as_str(),
        Party::Person { person: alice.clone() },
        Role::Editor,
    );
    put_role(
        &world,
        moved.as_str(),
        Party::Person { person: alice.clone() },
        Role::Admin,
    );
    put_role(
        &world,
        src.as_str(),
        Party::Person { person: bob.clone() },
        Role::Viewer,
    );

    let keep_grp = group("grp-dst");
    world
        .put_group(keep_grp.clone(), "DstTeam", ManagedBy::People)
        .expect("put dst group");
    world
        .add_group_member(&keep_grp, &grouped)
        .expect("add grouped to keep_grp");
    put_role(
        &world,
        src.as_str(),
        Party::Person {
            person: grouped.clone(),
        },
        Role::Viewer,
    );
    put_role(&world, dst.as_str(), Party::Group { group: keep_grp }, Role::Viewer);

    let src_grp = group("grp-src-only");
    world
        .put_group(
            src_grp.clone(),
            "SrcManaged",
            ManagedBy::Workspace { workspace: src.clone() },
        )
        .expect("put src group");
    put_role(&world, child.as_str(), Party::Group { group: src_grp }, Role::Viewer);

    let t_lost = thing("thing-src-tool");
    let t_src_def = thing("thing-src-default");
    let t_dst_def = thing("thing-dst-default");
    let t_fixed = thing("thing-fixed");
    put_thing(&world, &t_lost, &src, "test.tool", "SrcTool", false);
    put_thing(&world, &t_src_def, &src, "test.default", "SrcDefault", false);
    put_thing(&world, &t_dst_def, &dst, "test.default", "DstDefault", false);
    put_thing(&world, &t_fixed, &moved, "test.tool", "FixedTool", true);

    MoveFixture {
        world,
        owner,
        alice,
        bob,
        grouped,
        src,
        dst,
        moved,
        child,
        leaf,
        t_lost,
        t_fixed,
    }
}
