//! Replays fixtures/worktrees.json (recorded by fixtures/generate-worktrees.mjs from worktrees.ts): the same scripted
//! operations on fresh throwaway repositories give the same records, commits, merges (clean, conflicting, with
//! markers), setup links and copies, removals, prunes and errors. Temp roots, worktree ids and Git object ids are
//! normalized the same way as the generator (ids numbered by first appearance over the whole document).

use crate::common::JsonExt;
use delegation::worktrees::{
    self as wt, CommitOutcome, CreateWorktreeOptions, MergeSource, PruneOptions, WorktreeRecord,
    WorktreeSetup,
};
use std::path::{Path, PathBuf};
use std::process::Command;
use ultron_json::JsonValue as Value;
use ultron_regex::Regex;

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/worktrees.json");
    ultron_json::from_json_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn sh(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

fn setup(value: &Value) -> Option<WorktreeSetup> {
    let value = value.as_object()?;
    Some(WorktreeSetup {
        link: value.get("link").map(strings),
        copy: value.get("copy").map(strings),
        command: value
            .get("command")
            .and_then(Value::as_str)
            .map(String::from),
        timeout_ms: value.get("timeoutMs").and_then(Value::as_u64),
        clove: value
            .get("clove")
            .and_then(Value::as_str)
            .and_then(wt::CloveMode::parse),
    })
}

struct Run {
    name: String,
    root: PathBuf,
    records: Vec<WorktreeRecord>,
    commits: Vec<Option<CommitOutcome>>,
}

impl Run {
    fn path(&self, raw: &str) -> PathBuf {
        if let Some(rest) = raw.strip_prefix('$') {
            let (n, tail) = rest.split_once('/').map_or((rest, ""), |(n, t)| (n, t));
            let base = PathBuf::from(&self.records[n.parse::<usize>().unwrap()].path);
            return if tail.is_empty() {
                base
            } else {
                base.join(tail)
            };
        }
        self.root.join(raw)
    }

    fn op(&mut self, op: &[Value]) -> Result<Value, (String, bool)> {
        let kind = op[0].as_str().unwrap();
        let s = |i: usize| op[i].as_str().unwrap().to_string();
        let err = |e: wt::WorktreeError| (e.message, e.fallback);
        Ok(match kind {
            "init" => {
                let dir = self.root.join(s(1));
                std::fs::create_dir_all(&dir).unwrap();
                sh(&dir, &["init", "-q", "-b", "main"]);
                sh(&dir, &["config", "user.name", "Fixture"]);
                sh(&dir, &["config", "user.email", "fixture@example.com"]);
                for (path, text) in op[2].as_object().unwrap() {
                    let file = dir.join(path);
                    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                    std::fs::write(file, text.as_str().unwrap()).unwrap();
                }
                let quiet = [
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                ];
                sh(&dir, &[&quiet[..], &["add", "-A"]].concat());
                let message = format!("initial: {}", self.name);
                sh(
                    &dir,
                    &[&quiet[..], &["commit", "-q", "-m", &message]].concat(),
                );
                Value::Null
            }
            "write" => {
                let path = self.path(&s(1));
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, s(2)).unwrap();
                Value::Null
            }
            "symlink" => {
                let path = self.path(&s(2));
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::os::unix::fs::symlink(s(1), path).unwrap();
                Value::Null
            }
            "mkdir" => {
                std::fs::create_dir_all(self.path(&s(1))).unwrap();
                Value::Null
            }
            "rm" => {
                std::fs::remove_file(self.path(&s(1))).unwrap();
                Value::Null
            }
            "read" => std::fs::read_to_string(self.path(&s(1))).map_or(Value::Null, Value::from),
            "exists" => json!(std::fs::symlink_metadata(self.path(&s(1))).is_ok()),
            "ls" => {
                let dir = self.path(&s(1));
                let mut names: Vec<String> = std::fs::read_dir(&dir)
                    .unwrap()
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                Value::from(
                    names
                        .into_iter()
                        .map(|name| {
                            let info = std::fs::symlink_metadata(dir.join(&name)).unwrap();
                            if info.file_type().is_symlink() {
                                let link = std::fs::read_link(dir.join(&name)).unwrap();
                                json!({ "name": name, "link": link.display().to_string() })
                            } else {
                                json!({ "name": name, "dir": info.is_dir() })
                            }
                        })
                        .collect::<Vec<_>>(),
                )
            }
            "create" => {
                let o = &op[1];
                let setup = setup(o.at("setup"));
                let record = wt::create_child_worktree(&CreateWorktreeOptions {
                    cwd: &self.path(o.at("cwd").as_str().unwrap()),
                    session_id: o.at("sessionId").as_str().unwrap(),
                    name: o.at("name").as_str().unwrap(),
                    setup: setup.as_ref(),
                    now: 0.0,
                })
                .map_err(err)?;
                self.records.push(record.clone());
                self.commits.push(None);
                ultron_json::JsonEncode::to_json(&record)
            }
            "dirty" => json!(wt::list_dirty(&self.path(&s(1)))),
            "commit" | "commitPaths" => {
                let n = op[1].as_u64().unwrap() as usize;
                let record = &self.records[n];
                let outcome = if kind == "commit" {
                    let o = &op[2];
                    let message = wt::commit_message(
                        o.at("summary").as_str().unwrap(),
                        &record.name,
                        o.at("taskId").as_str(),
                        o.at("status").as_str().unwrap(),
                    );
                    wt::commit_child_worktree(record, &message, None)
                } else {
                    wt::commit_child_worktree(record, "limited", Some(&strings(&op[2])))
                }
                .map_err(err)?;
                self.commits[n] = Some(outcome.clone());
                outcome.to_json()
            }
            "merge" => {
                let n = op[2].as_u64().unwrap() as usize;
                let record = &self.records[n];
                let source = MergeSource {
                    name: record.name.clone(),
                    branch: record.branch.clone(),
                    base: record.base.clone(),
                    commit: self.commits[n].as_ref().unwrap().commit.clone(),
                };
                wt::merge_child_worktree(
                    &self.path(&s(1)),
                    &source,
                    op[3].as_str() == Some("markers"),
                )
                .map_err(err)?
                .to_json()
            }
            "remove" => {
                wt::remove_child_worktree(
                    &self.records[op[1].as_u64().unwrap() as usize],
                    op[2].as_bool() == Some(true),
                );
                Value::Null
            }
            "branches" => json!(
                sh(
                    &self.path(&s(1)),
                    &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
                )
                .lines()
                .map(String::from)
                .collect::<Vec<_>>()
            ),
            "records" => ultron_json::JsonEncode::to_json(&wt::list_records(&self.path(&s(1)))),
            "status" => json!(sh(
                &self.path(&s(1)),
                &["status", "--porcelain=v1", "--untracked-files=all"]
            )),
            "git" => {
                let cwd = if s(1).is_empty() {
                    self.root.clone()
                } else {
                    self.path(&s(1))
                };
                let args = strings(&op[2]);
                json!(sh(
                    &cwd,
                    &args.iter().map(String::as_str).collect::<Vec<_>>()
                ))
            }
            "notes" => {
                let record = &self.records[op[1].as_u64().unwrap() as usize];
                let env: ultron_json::JsonMap = wt::worktree_env(record)
                    .into_iter()
                    .map(|(k, v)| (k, json!(v)))
                    .collect();
                json!({ "env": env, "brief": wt::worktree_brief_note(record) })
            }
            "setupCommand" => {
                wt::run_setup_command(&self.records[op[1].as_u64().unwrap() as usize], None)
                    .map_err(err)?;
                Value::Null
            }
            "deadOwner" => {
                let record = &self.records[op[1].as_u64().unwrap() as usize];
                let path = Path::new(&record.common_dir)
                    .join(kernel::env::WORKTREES_DIR)
                    .join(format!("{}.json", record.id));
                let mut saved: WorktreeRecord =
                    ultron_json::from_json_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
                saved.owner.pid = 2147483646;
                std::fs::write(&path, format!("{}\n", wt::record_json(&saved))).unwrap();
                Value::Null
            }
            "prune" => {
                let o = &op[2];
                wt::prune_worktrees(
                    &self.path(&s(1)),
                    &PruneOptions {
                        select: None,
                        force: o.at("force").as_bool() == Some(true),
                        delete_branches: o.at("deleteBranches").as_bool() == Some(true),
                    },
                )
                .to_json()
            }
            other => panic!("unknown op {other}"),
        })
    }
}

/// The generator's normalization: roots, worktree ids, then 40-hex ids by first appearance in document order.
fn normalize(document: Value, roots: &[(String, Vec<String>)]) -> Value {
    let mut text = ultron_json::stringify_pretty(&document);
    for (root, ids) in roots {
        text = text.replace(root.as_str(), "<root>");
        for (n, id) in ids.iter().enumerate() {
            text = text.replace(id.as_str(), &format!("wt#{n}"));
        }
    }
    let hex = Regex::new(r"\b[0-9a-f]{40}\b").unwrap();
    let mut seen: Vec<String> = Vec::new();
    let text = hex.replace_all_fn(&text, |c: &ultron_regex::Captures<'_>| {
        let h = c.get(0).map_or("", |m| m.as_str()).to_string();
        let n = seen.iter().position(|s| *s == h).unwrap_or_else(|| {
            seen.push(h);
            seen.len() - 1
        });
        format!("#{n}")
    });
    let mut value: Value = ultron_json::from_json_str(&text).unwrap();
    fn fix(value: &mut Value) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(fix),
            Value::Object(map) => {
                if map.get("owner").is_some_and(Value::is_object) {
                    map.insert("owner".into(), json!({ "pid": 0, "host": "<host>" }));
                }
                if map.get("createdAt").is_some_and(Value::is_number) {
                    map.insert("createdAt".into(), json!(0));
                }
                map.iter_mut().map(|(_, v)| v).for_each(fix);
            }
            _ => {}
        }
    }
    for scenario in value
        .get_mut("scenarios")
        .and_then(Value::as_array_mut)
        .unwrap()
    {
        if let Some(steps) = scenario.get_mut("steps") {
            fix(steps);
        }
    }
    value
}

#[test]
fn delegation_worktrees_replay_typescript_scenarios() {
    let fixture = fixture();
    let mut scenarios = Vec::new();
    let mut roots = Vec::new();
    let mut keep = Vec::new();
    for scenario in fixture.at("scenarios").as_array().unwrap() {
        let dir = crate::common::TempDir::new("test");
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let mut run = Run {
            name: scenario.at("name").as_str().unwrap().to_string(),
            root: root.clone(),
            records: Vec::new(),
            commits: Vec::new(),
        };
        let mut steps = Vec::new();
        for step in scenario.at("steps").as_array().unwrap() {
            let op = step.at("op").as_array().unwrap();
            steps.push(match run.op(op) {
                Ok(result) => json!({ "op": step.at("op"), "result": result }),
                Err((error, fallback)) => {
                    json!({ "op": step.at("op"), "error": error, "fallback": fallback })
                }
            });
        }
        roots.push((
            root.display().to_string(),
            run.records.iter().map(|r| r.id.clone()).collect(),
        ));
        scenarios.push(json!({ "name": scenario.at("name"), "steps": steps }));
        keep.push(dir);
    }
    let got = normalize(json!({ "scenarios": scenarios }), &roots);
    for (g, w) in got
        .at("scenarios")
        .as_array()
        .unwrap()
        .iter()
        .zip(fixture.at("scenarios").as_array().unwrap())
    {
        for (gs, ws) in g
            .at("steps")
            .as_array()
            .unwrap()
            .iter()
            .zip(w.at("steps").as_array().unwrap())
        {
            assert_eq!(gs, ws, "{}", w.at("name"));
        }
    }
    assert_eq!(got.at("scenarios"), fixture.at("scenarios"));
}

#[test]
fn delegation_worktree_pure_helpers_match_typescript() {
    let fixture = fixture();
    for case in fixture.at("pure").at("commitMessage").as_array().unwrap() {
        let a = case.at("args").as_array().unwrap();
        assert_eq!(
            wt::commit_message(
                a[0].as_str().unwrap(),
                a[1].as_str().unwrap(),
                a[2].as_str(),
                a[3].as_str().unwrap()
            ),
            case.at("result").as_str().unwrap(),
            "{a:?}"
        );
    }
    for case in fixture.at("pure").at("conflictHunks").as_array().unwrap() {
        let got: Vec<Value> = wt::conflict_hunks(case.at("text").as_str().unwrap())
            .into_iter()
            .map(|h| json!({ "line": h.line, "ours": h.ours, "theirs": h.theirs }))
            .collect();
        assert_eq!(&Value::from(got), case.at("result"), "{}", case.at("text"));
    }
    for case in fixture.at("pure").at("keepWorktrees").as_array().unwrap() {
        assert_eq!(
            &json!(wt::keep_worktrees(case.at("value").as_str())),
            case.at("result"),
            "{}",
            case.at("value")
        );
    }
}

/// A same-size edit made in the second its file was staged is in the snapshot even when the snapshot is taken a
/// second later, as the real index sees it (`git diff` reports it): the index copy keeps the index's mtime, so Git
/// still treats the entry as racily clean and rehashes it. A copy with a fresh mtime trusted the stale stat and the
/// snapshot left the edit out (the load-only flake of `delegation_worktrees_replay_typescript_scenarios`, whose
/// conflicting merge then came back as "changed during the merge").
#[test]
fn delegation_worktree_snapshot_keeps_a_same_second_same_size_edit() {
    let dir = crate::common::TempDir::new("test");
    let top = std::fs::canonicalize(dir.path()).unwrap();
    sh(&top, &["init", "-q", "-b", "main"]);
    sh(&top, &["config", "user.name", "Fixture"]);
    sh(&top, &["config", "user.email", "fixture@example.com"]);
    let file = top.join("a.txt");
    let index = top.join(".git/index");
    let second = |path: &Path| {
        std::fs::metadata(path)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    // Commit, then rewrite with the same size within the second the file was staged (setup only: a run that crosses
    // a second boundary commits again). The index is last written by that commit, while the content still matched.
    let commit = [
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "base",
    ];
    loop {
        std::fs::write(&file, "shared\n").unwrap();
        let staged = second(&file);
        sh(&top, &["add", "a.txt"]);
        sh(&top, &commit);
        std::fs::write(&file, "parent\n").unwrap();
        if second(&file) == staged && second(&index) == staged {
            break;
        }
    }
    let head = sh(&top, &["rev-parse", "HEAD"]).trim().to_string();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    // The real index sees the edit (`git diff` writes no index).
    assert_eq!(sh(&top, &["diff", "--name-only"]), "a.txt\n");
    let (commit, dirty) = wt::snapshot_working_tree(&top, &head, "snapshot").unwrap();
    assert!(dirty);
    assert_eq!(sh(&top, &["show", &format!("{commit}:a.txt")]), "parent\n");
}
