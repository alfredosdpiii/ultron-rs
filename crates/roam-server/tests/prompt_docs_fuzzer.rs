use roam_server::doc_index::{DocError, DocIndex, PluginDocSource};
use roam_server::prompt_sources::{
    DEFAULT_MAX_SOURCE_BYTES, InstructionEntry, MachineTarget, PluginGuidanceEntry, PromptAssembler,
    PromptAssemblyRequest, PromptSourceKind, PromptSwitches, TrustLabel,
};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }
}

fn write_bytes(path: &Path, data: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    fs::write(path, data).expect("write");
}

fn check_golden_order(kinds: &[PromptSourceKind]) {
    for pair in kinds.windows(2) {
        assert!(
            pair[0] <= pair[1],
            "InvGoldenOrderDeterministic violated: {:?} preceded {:?}",
            pair[0],
            pair[1]
        );
    }
}

#[test]
fn prompt_docs_stateful_fuzzer_64_seeds_16k_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 260; // 64 * 260 = 16,640 ops (>= 16,000)

    let mut total_ops = 0usize;
    let traversal_probes = [
        "../secret",
        "acme.fz:../README",
        "acme.fz:a/b",
        "/etc/passwd",
        "acme.fz:%2e%2e",
        "acme.fz:bad\0id",
    ];

    for seed in 1..=SEEDS {
        let mut rng = XorShift64(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x517c_c1b7_2722_0a95);
        let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
        let server_home = tmp.path().join("srv");
        let machine_home = tmp.path().join("mach");
        let repo_root = tmp.path().join("repo");
        let places = [
            repo_root.join("a"),
            repo_root.join("a/b"),
            repo_root.join("a/b/c"),
            repo_root.join("other/x"),
        ];
        for p in &places {
            fs::create_dir_all(p).expect("place");
        }
        fs::create_dir_all(&server_home).expect("srv");
        fs::create_dir_all(&machine_home).expect("mach");

        write_bytes(&repo_root.join("AGENTS.md"), b"root-init");
        write_bytes(
            &places[0].join(".pi/skills/sk0/SKILL.md"),
            b"---\nname: sk0\ndescription: Skill zero\n---\nBody0",
        );

        let plugin_root = tmp.path().join("plugin_fz");
        write_bytes(
            &plugin_root.join("README.md"),
            b"# Fuzz Plugin\n\n## Alpha\n\nAlpha v0.\n\n## Beta\n\nBeta v0.\n",
        );
        write_bytes(&plugin_root.join("docs/topic.md"), b"# Topic\n\n## One\n\nBody1.\n");

        let assembler = PromptAssembler::new(16);
        let doc_index = DocIndex::new(16 * 1024);
        doc_index.register_plugin(PluginDocSource {
            plugin_id: "acme.fz".to_owned(),
            title: "Fuzz Plugin".to_owned(),
            description: "Fuzzing".to_owned(),
            root_dir: plugin_root.clone(),
            active: true,
        });

        let mut current_place = 0usize;
        let mut switches = PromptSwitches::default();
        let mut plugin_active = true;
        let mut edit_rev = 0u64;

        for op in 0..OPS_PER_SEED {
            total_ops += 1;
            match rng.range(8) {
                0 => {
                    current_place = rng.range(places.len());
                }
                1 => {
                    edit_rev += 1;
                    let idx = rng.range(places.len());
                    let marker = format!("EDIT_MARKER_{seed}_{edit_rev}");
                    write_bytes(&places[idx].join("AGENTS.md"), marker.as_bytes());
                }
                2 => {
                    switches.agents_project_ancestors_enabled = (rng.next() & 1) == 0;
                    if (rng.next() & 1) == 0 {
                        switches.disabled_plugins.insert("acme.fz".to_owned());
                    } else {
                        switches.disabled_plugins.remove("acme.fz");
                    }
                    if (rng.next() & 1) == 0 {
                        switches.disabled_skills.insert("sk0".to_owned());
                    } else {
                        switches.disabled_skills.remove("sk0");
                    }
                }
                3 | 4 => {
                    let req = PromptAssemblyRequest {
                        target: MachineTarget {
                            machine_id: "fz-machine".to_owned(),
                            server_home: server_home.clone(),
                            machine_home: machine_home.clone(),
                            working_dir: places[current_place].clone(),
                            git_root: Some(repo_root.clone()),
                            is_remote: (op & 1) == 0,
                            project_trusted: true,
                        },
                        system_instruction: Some("Sys".to_owned()),
                        workspace_instructions: vec![InstructionEntry {
                            id: "ws-1".to_owned(),
                            name: "WS".to_owned(),
                            text: "ws-body".to_owned(),
                            scope_rank: 1,
                            disabled: false,
                            revision: 1,
                        }],
                        plugin_guidance: vec![PluginGuidanceEntry {
                            plugin_id: "acme.fz".to_owned(),
                            title: "Fuzz".to_owned(),
                            text: "FUZZ_GUIDANCE_SECRET".to_owned(),
                            trust: TrustLabel::PluginInstalled,
                            active: plugin_active,
                            revision: edit_rev,
                        }],
                        switches: switches.clone(),
                        invoked_skills: vec!["sk0".to_owned()],
                        token_budget: if (rng.next() % 4) == 0 { Some(40) } else { None },
                        max_file_bytes: DEFAULT_MAX_SOURCE_BYTES,
                    };

                    let a1 = assembler.assemble(&req);
                    let a2 = assembler.assemble(&req);
                    assert!(a2.cache_hit, "second identical assemble must hit cache");
                    assert_eq!(a1.rendered, a2.rendered, "InvRevisionCacheCoherent");
                    assert_eq!(a1.fingerprint, a2.fingerprint);

                    let kinds: Vec<PromptSourceKind> = a1.segments.iter().map(|s| s.origin.kind).collect();
                    check_golden_order(&kinds);

                    if !plugin_active || switches.disabled_plugins.contains("acme.fz") {
                        assert!(!a1.rendered.contains("FUZZ_GUIDANCE_SECRET"));
                    }
                    if switches.disabled_skills.contains("sk0") {
                        assert!(!a1.rendered.contains("Body0"));
                    }
                    if !switches.agents_project_ancestors_enabled {
                        assert!(
                            !a1.segments.iter().any(|s| s.origin.kind == PromptSourceKind::AgentsFile
                                && s.origin.trust == TrustLabel::ProjectTrusted)
                        );
                    }
                }
                5 => {
                    plugin_active = !plugin_active;
                    doc_index.set_plugin_active("acme.fz", plugin_active);
                    let listed = doc_index.list(None, false);
                    let present = listed.iter().any(|d| d.id == "acme.fz");
                    assert_eq!(present, plugin_active);
                }
                6 => {
                    edit_rev += 1;
                    let body = format!("# Fuzz Plugin\n\n## Alpha\n\nAlpha rev {edit_rev}.\n\n## Beta\n\nBeta.\n");
                    write_bytes(&plugin_root.join("README.md"), body.as_bytes());
                    if plugin_active {
                        let sec = doc_index.section("acme.fz", "Alpha").expect("alpha section");
                        assert!(sec.content.contains(&format!("Alpha rev {edit_rev}.")));
                        assert!(!sec.content.contains("## Beta"));
                    } else {
                        assert!(matches!(
                            doc_index.section("acme.fz", "Alpha"),
                            Err(DocError::NotFound { .. })
                        ));
                    }
                }
                _ => {
                    let probe = traversal_probes[rng.range(traversal_probes.len())];
                    assert!(
                        matches!(doc_index.read(probe, None), Err(DocError::InvalidTopicPath { .. })),
                        "InvNoTopicTraversal violated for {probe:?}"
                    );
                }
            }
        }
    }

    assert!(total_ops >= 16_000);
}
