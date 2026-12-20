//! Runtime guide contract tests for durable Rust APIs vs TypeScript baseline.

use resources::runtime_guide::{
    EventDelivery, GuideReader, MemoryGuidance, RuntimeGuideOptions, rlm_runtime_prompt,
};

#[test]
fn guide_names_spawn_contracts() {
    let plain = rlm_runtime_prompt(&["rlm"], &RuntimeGuideOptions::default()).unwrap();
    let rust = rlm_runtime_prompt(
        &["rlm"],
        &RuntimeGuideOptions {
            durable_apis: true,
            ..Default::default()
        },
    )
    .unwrap();
    let sentence = concat!(
        "Contracts: `rlm.spawn(brief, name=..., contract={\"checks\": ",
        "[{\"run\": \"cargo test -q\"}, {\"changed_files_within\": [\"src/**\"]}]}, ",
        "hop={\"retry\": 1})` makes the host run the checks itself when the child ends, ",
        "and its result's `check[\"contract\"][\"verdict\"]` is \"verified\" or ",
        "\"contract_failed\" (`help(rlm.spawn)`)."
    );
    assert!(rust.contains(sentence), "{rust}");
    assert!(!plain.contains("contract_failed"));
    let delegation = rust.find("## Delegation").unwrap();
    let next = delegation + rust[delegation..].find("\n## ").unwrap();
    assert!(rust[delegation..next].contains(sentence));
}

#[test]
fn guide_points_at_schedule() {
    let plain = rlm_runtime_prompt(&["rlm"], &RuntimeGuideOptions::default()).unwrap();
    let rust = rlm_runtime_prompt(
        &["rlm"],
        &RuntimeGuideOptions {
            durable_apis: true,
            ..Default::default()
        },
    )
    .unwrap();
    for guidance in [
        "keep watching",
        "babysit this PR",
        "loop this every 5 minutes",
        "stop watching",
        "cancel the loop",
        "schedule.watch_pr",
        "schedule.loop",
        "schedule.list()",
        "schedule.cancel(id_or_name)",
        "unchanged polls do not wake a model",
        "Closed/merged ends both",
        "three consecutive failures",
        "24h and 100 model wakes",
        "Never merge without separate authorization",
        "Opening a PR alone never requests monitoring",
    ] {
        assert!(rust.contains(guidance), "{guidance} missing from {rust}");
    }
    assert!(!plain.contains("schedule."));
    assert_eq!(rust.matches("- Interpret explicit requests like").count(), 1);
}

#[test]
fn guide_points_at_diagram_mermaid() {
    let plain = rlm_runtime_prompt(&["rlm"], &RuntimeGuideOptions::default()).unwrap();
    let rust = rlm_runtime_prompt(
        &["rlm"],
        &RuntimeGuideOptions {
            durable_apis: true,
            ..Default::default()
        },
    )
    .unwrap();
    let line = concat!(
        "- `await diagram.mermaid(text)` renders Mermaid to an SVG and PNG in your theme ",
        "and shows the user the PNG; you get its path (`help(diagram)`)."
    );
    assert!(rust.ends_with(&format!("\n{line}")), "{rust}");
    assert!(!plain.contains("diagram"));
    assert_eq!(rust.matches("diagram.mermaid").count(), 1);
}

#[test]
fn guide_wording_per_lane_mode() {
    let guide = |delivery, reader, host_waits| {
        rlm_runtime_prompt(
            &["rlm"],
            &RuntimeGuideOptions {
                delivery,
                reader,
                host_waits,
                durable_apis: true,
                ..Default::default()
            },
        )
        .unwrap()
    };
    let woken = guide(EventDelivery::Wake, GuideReader::Root, true);
    assert!(woken.contains(concat!(
        "With nothing of your own left, end your turn: each end arrives as a `child_done` ",
        "event, and `await rlm.collect(hs)` then returns the results (it does not wait: ",
        "while a selected child runs it raises). Trust only"
    )));
    assert!(woken.contains("which starts a new turn if yours ended"));
    assert!(woken.contains("`await schedule.every(\"1h\", prompt)`"));

    let ts = guide(EventDelivery::Wake, GuideReader::Root, false);
    assert!(ts.contains(concat!(
        "With nothing of your own left, `await rlm.collect(hs)` (free), or end your turn: ",
        "each end arrives as a `child_done` event. Trust only"
    )));
    for delivery in [EventDelivery::NextCall, EventDelivery::Off] {
        let awaiting = guide(delivery, GuideReader::Root, true);
        assert!(awaiting.contains(
            "With nothing of your own left, `await rlm.collect(hs)` (free). Trust only"
        ));
        assert!(!awaiting.contains("end your turn: each end"));
    }

    let child = guide(EventDelivery::Wake, GuideReader::Subagent { swarm: true }, true);
    assert!(child.contains(concat!(
        "Nothing needs polling, and nothing wakes you: your reply ends your run. Before ",
        "replying, await what your answer still needs (`await rlm.collect(hs)` waits for ",
        "your subagents, `await job.result()` for a job; waiting costs no model turns)."
    )));
    assert!(child.contains(concat!(
        "A command still running after 30 s continues as a job ",
        "(`out.job`; `await out.job.result()` waits for it)"
    )));
    assert!(child.contains(
        "With nothing of your own left, `await rlm.collect(hs)` (free). Trust only"
    ));
    assert!(!child.contains("starts a new turn"));
    assert!(!child.contains("end your turn"));
    assert!(!child.contains("schedule."));
    assert!(child.contains("`await swarm.route(question)`"));
    assert!(child.contains("`await rlm.images.generate("));

    let memory = guide(
        EventDelivery::Wake,
        GuideReader::Subagent { swarm: false },
        true,
    );
    assert!(!memory.contains("swarm."));
    assert!(!memory.contains("keep=True"));
    assert!(!memory.contains("schedule."));
    assert!(memory.contains("`await diagram.mermaid(text)`"));

    let off_child = guide(
        EventDelivery::Off,
        GuideReader::Subagent { swarm: true },
        false,
    );
    assert!(off_child.contains(
        "Completions are not announced in this session (ULTRON_ASYNC_EVENTS=off)"
    ));
}

#[test]
fn guide_apis_memory_tiers_and_footer() {
    let guide = |options: RuntimeGuideOptions| rlm_runtime_prompt(&["rlm"], &options).unwrap();
    let durable = |reader| RuntimeGuideOptions {
        reader,
        durable_apis: true,
        host_waits: true,
        delivery: EventDelivery::Wake,
        ..Default::default()
    };
    let needles = [
        "`await sessions.search(",
        "`await judge.decide(",
        "`await knowledge.relations(",
        "`await knowledge.contract(",
        "`run = await skills.run(",
        "`await budget.estimate(plan)`",
        "`await rlm.progress()`",
        "`context=\"retrieve\"`",
        "Long-term memory is for what you cannot see next time",
    ];
    let plain = guide(RuntimeGuideOptions::default());
    for reader in [
        GuideReader::Root,
        GuideReader::Subagent { swarm: true },
        GuideReader::Subagent { swarm: false },
    ] {
        let text = guide(durable(reader));
        for needle in needles {
            assert_eq!(text.matches(needle).count(), 1, "{reader:?} {needle}");
            assert!(!plain.contains(needle), "{needle}");
        }
        assert!(!text.contains("check memory for it"));
        assert!(!text.contains("memory.topic"));
        assert!(!text.contains("[t+"));
    }
    let procedure = concat!(
        " Before answering about a topic, check memory for it (`memory.prepare`); ",
        "test a theory before you keep it."
    );
    let weak = guide(RuntimeGuideOptions {
        memory: MemoryGuidance::PurposeAndProcedure,
        ..durable(GuideReader::Subagent { swarm: true })
    });
    assert!(
        weak.contains(&format!(
            "call these for anything else.{procedure} A fact tied to files"
        )),
        "{weak}"
    );
    let topics = guide(RuntimeGuideOptions {
        memory_topics: true,
        ..durable(GuideReader::Root)
    });
    assert!(topics.contains(concat!(
        "once that text is gone. `memory.topic()` lists the topic pages dreaming wrote, ",
        "`memory.topic(name)` reads one.\n"
    )));
    let footer = concat!(
        "Each rlm result ends with `[t+<time since the session started> ",
        "ctx <tokens of the request that ran it>]`."
    );
    let on = guide(RuntimeGuideOptions {
        result_footer: true,
        ..durable(GuideReader::Root)
    });
    assert!(
        on.contains(&format!(
            "re-create imports and functions.\n{footer}\nNothing needs polling"
        )),
        "{on}"
    );
    let ts = guide(RuntimeGuideOptions {
        memory: MemoryGuidance::PurposeAndProcedure,
        memory_topics: true,
        result_footer: true,
        ..Default::default()
    });
    assert_eq!(ts, plain);
}

#[test]
fn guide_ergonomics_line_durable_only() {
    let plain = rlm_runtime_prompt(&["rlm"], &RuntimeGuideOptions::default()).unwrap();
    let rust = rlm_runtime_prompt(
        &["rlm"],
        &RuntimeGuideOptions {
            durable_apis: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!plain.contains("rlm.gather"));
    assert!(!plain.contains("last_output"));
    assert!(!plain.contains("ctx.export()"));
    assert!(rust.contains("rlm.gather"));
    assert!(rust.contains("last_output"));
    assert!(rust.contains("ctx.export()"));
}
