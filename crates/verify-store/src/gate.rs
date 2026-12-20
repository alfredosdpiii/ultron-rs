//! Unified synchronous pre-PR verification gate backed by `~/.ultron/verify/<repo-id>/`.

use crate::VerifyStore;
use crate::codemods::run_codemod_gate;
use crate::contracts::run_contracts_gate;
use crate::deadcode::run_deadcode_gate;
use crate::formal::run_formal_gate;
use crate::hermetic::run_hermetic_ci;
use crate::offload::run_mutation_gate;
use crate::pbt::run_pbt_gate;
use crate::replay::run_replay_gate;
use crate::rule_evals::run_rule_eval_gate;
use crate::ui_fuzz::run_ui_fuzz_gate;
use std::path::Path;
use proc_shim::command::{Command, Stdio};
use ultron_json::{JsonEncode, JsonMap, JsonValue};

#[derive(Debug, Clone)]
pub struct VerifyGateOptions {
    pub base: String,
    pub run_codemods: bool,
    pub run_deadcode: bool,
    pub run_formal: bool,
    pub run_pbt: bool,
    pub run_ui_fuzz: bool,
    pub run_contracts: bool,
    pub run_replay: bool,
    pub run_hermetic_ci: bool,
    pub run_mutations: bool,
    pub run_rule_evals: bool,
    pub offload_hosts: Vec<String>,
}

impl VerifyGateOptions {
    pub fn full(base: impl Into<String>) -> Self {
        Self {
            base: base.into(),
            run_codemods: true,
            run_deadcode: true,
            run_formal: true,
            run_pbt: true,
            run_ui_fuzz: true,
            run_contracts: true,
            run_replay: true,
            run_hermetic_ci: true,
            run_mutations: true,
            run_rule_evals: true,
            offload_hosts: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct VerifyGateReport {
    pub repo_id: String,
    pub store_root: String,
    pub blocking: Vec<String>,
    pub warnings: Vec<String>,
    pub not_checked: Vec<String>,
    pub mutation_host: Option<String>,
}

impl JsonEncode for VerifyGateReport {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::with_capacity(6);
        map.insert("repo_id".to_string(), self.repo_id.to_json());
        map.insert("store_root".to_string(), self.store_root.to_json());
        map.insert("blocking".to_string(), self.blocking.to_json());
        map.insert("warnings".to_string(), self.warnings.to_json());
        map.insert("not_checked".to_string(), self.not_checked.to_json());
        map.insert("mutation_host".to_string(), self.mutation_host.to_json());
        JsonValue::Object(map)
    }
}

impl VerifyGateReport {
    pub fn passed(&self) -> bool {
        self.blocking.is_empty()
    }
}

fn git_diff_output(repo_root: &Path, args: &[&str]) -> String {
    Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map_or_else(String::new, |out| {
            String::from_utf8_lossy(&out.stdout).to_string()
        })
}

/// Run the full external verification gate for `repo_root` against `opts.base`.
pub fn run_verify_gate(repo_root: &Path, opts: &VerifyGateOptions) -> VerifyGateReport {
    let store = match VerifyStore::open(repo_root) {
        Ok(opened) => opened,
        Err(err) => {
            return VerifyGateReport {
                blocking: vec![format!("verify-store: failed to open store: {err}")],
                ..VerifyGateReport::default()
            };
        }
    };
    run_verify_gate_with_store(&store, repo_root, opts)
}

/// Run the verification gate using an already-opened `VerifyStore` (useful for tests).
pub fn run_verify_gate_with_store(
    store: &VerifyStore,
    repo_root: &Path,
    opts: &VerifyGateOptions,
) -> VerifyGateReport {
    let mut report = VerifyGateReport {
        repo_id: store.repo_id.clone(),
        store_root: store.paths.root.to_string_lossy().to_string(),
        ..VerifyGateReport::default()
    };

    let changed_files: Vec<String> = git_diff_output(repo_root, &["diff", "--name-only", &opts.base])
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    let diff_text = git_diff_output(repo_root, &["diff", &opts.base]);

    if opts.run_codemods {
        let res = run_codemod_gate(repo_root, &store.paths, false);
        report.blocking.extend(res.blocking);
        report.warnings.extend(res.warnings);
        report.not_checked.extend(res.not_checked);
    }

    if opts.run_deadcode {
        let res = run_deadcode_gate(repo_root, &store.paths, &store.profile);
        report.blocking.extend(res.blocking);
        report.warnings.extend(res.warnings);
        report.not_checked.extend(res.not_checked);
    }

    if opts.run_formal {
        let res = run_formal_gate(repo_root, &store.paths, &changed_files);
        report.blocking.extend(res.blocking);
        report.not_checked.extend(res.not_checked);
    }

    if opts.run_pbt {
        let res = run_pbt_gate(repo_root, &store.paths);
        report.blocking.extend(res.blocking);
        report.not_checked.extend(res.not_checked);
    }

    if opts.run_ui_fuzz {
        let res = run_ui_fuzz_gate(repo_root, &store.paths, &changed_files);
        report.blocking.extend(res.blocking);
        report.not_checked.extend(res.not_checked);
    }

    if opts.run_contracts {
        let res = run_contracts_gate(repo_root, &store.paths, &opts.base, &changed_files);
        report.blocking.extend(res.blocking);
        report.not_checked.extend(res.not_checked);
    }

    if opts.run_replay {
        let res = run_replay_gate(repo_root, &store.paths);
        report.blocking.extend(res.blocking);
    }

    if opts.run_hermetic_ci {
        let res = run_hermetic_ci(repo_root, &store.paths);
        report.blocking.extend(res.blocking);
        report.not_checked.extend(res.not_checked);
    }

    if opts.run_mutations {
        let res = run_mutation_gate(
            repo_root,
            &store.paths,
            &store.profile,
            &opts.base,
            &diff_text,
            &changed_files,
            &opts.offload_hosts,
        );
        report.blocking.extend(res.blocking);
        report.warnings.extend(res.warnings);
        report.not_checked.extend(res.not_checked);
        report.mutation_host = res.executed_on;
    }

    if opts.run_rule_evals {
        let res = run_rule_eval_gate(repo_root, &store.paths, &opts.base, &changed_files);
        report.blocking.extend(res.blocking);
        report.warnings.extend(res.warnings);
        report.not_checked.extend(res.not_checked);
    }

    report
}
