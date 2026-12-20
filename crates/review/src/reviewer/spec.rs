//! Test-environment resolution and engine-spec construction for pull-request reviews.

use ultron_json::{JsonEncode, JsonMap as Map, JsonValue as Value};

use super::diffs::{PreparedDiffs, changed_lines, unapproved_sources};
use super::knowledge::{backfill_notes, index_knowledge, learned_guide, repo_key, repo_ledger};
use super::run::MAX_REPLY_CHARS;
use super::{Prepared, PreparedEnvironment, ReviewerDeps};
use crate::checkout::Checkout;
use crate::github::{Comment, Error, GitHub, PullRef, pull_key};
use crate::ledger::lessons_for;
use crate::local::{expand_path, find_checkout};
use crate::settings::{engine_settings, tests_eligible};
use crate::state::PostedFinding;

pub(super) struct TestEnvSetup {
    run_tests: bool,
    test_env: Option<String>,
    prepared_env: Option<PreparedEnvironment>,
    test_checkout: Option<String>,
}

fn log_prepared_env(deps: &ReviewerDeps, r: &PullRef, env: &PreparedEnvironment) {
    let summary = if env.prepared.is_empty() {
        "nothing prepared".to_string()
    } else {
        env.prepared.join("; ")
    };
    let failures = if env.failures.is_empty() {
        String::new()
    } else {
        format!("; failed: {}", env.failures.join("; "))
    };
    let cached = if env.cached { " (cached)" } else { "" };
    (deps.log)(&format!(
        "{}: environment {}{cached}: {summary}{failures}",
        pull_key(r),
        env.hash,
    ));
}

fn try_prepare_cached_env(
    deps: &ReviewerDeps,
    r: &PullRef,
    checkout: Option<&Checkout>,
    enabled: bool,
) -> Option<PreparedEnvironment> {
    if !enabled {
        return None;
    }
    let (checkout, environments) = (checkout?, deps.environments.as_ref()?);
    let log = |line: &str| (deps.log)(&format!("{}: {line}", pull_key(r)));
    match environments.prepare(&checkout.work_dir, &log) {
        Ok(env) => {
            log_prepared_env(deps, r, &env);
            Some(env)
        }
        Err(error) => {
            (deps.log)(&format!("{}: prepare failed: {error}", pull_key(r)));
            None
        }
    }
}

fn should_run_tests(
    deps: &ReviewerDeps,
    github: &GitHub,
    r: &PullRef,
    prepared: &Prepared,
    checkout: Option<&Checkout>,
) -> Result<bool, Error> {
    if checkout.is_none() || prepared.recheck_only || deps.config.mode == "fast" || !deps.config.run_tests {
        return Ok(false);
    }
    Ok(tests_eligible(&deps.config, &r.owner, github.can_push(r)?))
}

fn resolve_test_checkout(
    deps: &ReviewerDeps,
    r: &PullRef,
    prepared_env: Option<&PreparedEnvironment>,
    run_tests: bool,
    has_test_env: bool,
) -> Option<String> {
    if let Some(env) = prepared_env.filter(|env| !env.prepared.is_empty()) {
        return Some(env.dir.clone());
    }
    if run_tests && !has_test_env && !deps.config.checkout_roots.is_empty() {
        return find_checkout(deps.runner.as_ref(), &deps.config.checkout_roots, r);
    }
    None
}

pub(super) fn prepare_test_env(
    deps: &ReviewerDeps,
    github: &GitHub,
    prepared: &Prepared,
    checkout: Option<&Checkout>,
) -> Result<TestEnvSetup, Error> {
    let r = &prepared.candidate.pull;
    let run_tests = should_run_tests(deps, github, r, prepared, checkout)?;
    let test_env = deps
        .config
        .test_env
        .get(&format!("{}/{}", r.owner, r.repo).to_lowercase())
        .cloned();
    let prepared_env = try_prepare_cached_env(
        deps,
        r,
        checkout,
        run_tests && test_env.is_none() && deps.config.prepare_envs,
    );
    let has_env = test_env.is_some();
    let test_checkout = resolve_test_checkout(deps, r, prepared_env.as_ref(), run_tests, has_env);
    Ok(TestEnvSetup {
        run_tests,
        test_env,
        prepared_env,
        test_checkout,
    })
}

fn other_review_comments(review_comments: &[Comment], me: &str) -> Vec<Value> {
    review_comments
        .iter()
        .filter(|comment| comment.user.to_lowercase() != me && comment.path.is_some())
        .map(|comment| {
            let mut item = Map::new();
            item.insert("author".into(), comment.user.to_json());
            item.insert("body".into(), comment.body.to_json());
            if let Some(path) = &comment.path {
                item.insert("path".into(), path.to_json());
            }
            if let Some(line) = comment.line {
                item.insert("line".into(), line.to_json());
            }
            Value::Object(item)
        })
        .collect()
}

fn insert_checkout_and_promotion(
    spec: &mut Map,
    deps: &ReviewerDeps,
    github: &GitHub,
    r: &PullRef,
    checkout: Option<&Checkout>,
    diffs: &PreparedDiffs,
    name: &str,
) {
    if let Some(checkout) = checkout {
        spec.insert("workDir".into(), checkout.work_dir.to_json());
        spec.insert("baseSha".into(), checkout.merge_base.to_json());
        if let Some(knowledge) = index_knowledge(deps, &repo_key(r), &checkout.work_dir, "HEAD") {
            spec.insert("knowledge".into(), knowledge);
            if deps.config.learn {
                backfill_notes(deps, r, github, name);
            }
        }
    }
    if let Some(delta) = diffs.promotion.as_ref().filter(|delta| changed_lines(&delta.diff) == 0) {
        let unapproved = unapproved_sources(github, r, &diffs.promotion_inputs, &delta.sources);
        if unapproved.is_empty() {
            spec.insert("carried".into(), Value::Bool(true));
        } else {
            (deps.log)(&format!(
                "{name}: carries only reviewed lines, but {} not approved: no approval",
                unapproved.join(", ")
            ));
            spec.insert("unapprovedSources".into(), unapproved.to_json());
        }
    }
}

fn insert_test_env_spec(spec: &mut Map, env_setup: &TestEnvSetup) {
    spec.insert("runTests".into(), Value::Bool(env_setup.run_tests));
    if let Some(test_env) = env_setup.test_env.as_ref().filter(|_| env_setup.run_tests) {
        spec.insert("testEnv".into(), test_env.to_json());
        spec.insert("testEnvKind".into(), Value::String("testEnv".into()));
    }
    let use_prepared = env_setup.prepared_env.as_ref().filter(|env| !env.prepared.is_empty());
    if let Some(test_checkout) = &env_setup.test_checkout {
        spec.insert("testCheckout".into(), test_checkout.to_json());
        let kind = if use_prepared.is_some() { "prepared" } else { "checkout" };
        spec.insert("testEnvKind".into(), Value::String(kind.into()));
    }
    if let Some(env) = use_prepared {
        spec.insert("testToolchain".into(), env.toolchain.to_json());
        if !env.failures.is_empty() {
            spec.insert("testEnvFailures".into(), env.failures.to_json());
        }
    }
}

fn earlier_spec_items(earlier: &[PostedFinding], review_comments: &[Comment], me: &str) -> Vec<Value> {
    earlier
        .iter()
        .map(|finding| {
            let mut item = Map::new();
            item.insert("id".into(), finding.id.to_json());
            item.insert("file".into(), finding.file.to_json());
            item.insert("line".into(), finding.line.to_json());
            item.insert("severity".into(), finding.severity.to_json());
            item.insert("claim".into(), finding.claim.to_json());
            let replies = finding_replies(finding, review_comments, me);
            if !replies.is_empty() {
                item.insert("replies".into(), Value::Array(replies));
            }
            Value::Object(item)
        })
        .collect()
}

fn finding_replies(finding: &PostedFinding, review_comments: &[Comment], me: &str) -> Vec<Value> {
    let Some(root) = finding.comment_id else {
        return Vec::new();
    };
    review_comments
        .iter()
        .filter(|comment| comment.in_reply_to == Some(root) && comment.user.to_lowercase() != me)
        .map(|comment| {
            let mut item = Map::new();
            item.insert("author".into(), comment.user.to_json());
            item.insert("body".into(), Value::String(jsrt::utf16::head(&comment.body, MAX_REPLY_CHARS).to_string()));
            Value::Object(item)
        })
        .collect()
}

#[expect(clippy::too_many_arguments, reason = "internal review spec builder")]
pub(super) fn build_engine_spec(
    deps: &ReviewerDeps,
    github: &GitHub,
    prepared: &Prepared,
    checkout: Option<&Checkout>,
    diffs: &PreparedDiffs,
    env_setup: &TestEnvSetup,
    review_comments: &[Comment],
    earlier: &[PostedFinding],
    ci: Option<&str>,
    scratch: &str,
    me: &str,
    name: &str,
) -> Value {
    let r = &prepared.candidate.pull;
    let pull = &prepared.pull;
    let lessons = if deps.config.learn {
        let ledger = repo_ledger(&deps.store.read(), &repo_key(r));
        lessons_for(&ledger, &jsrt::date::iso_string((deps.now)()))
    } else {
        Vec::new()
    };
    let mut spec = Map::new();
    insert_checkout_and_promotion(&mut spec, deps, github, r, checkout, diffs, name);
    insert_test_env_spec(&mut spec, env_setup);
    if prepared.recheck_only {
        spec.insert("recheckOnly".into(), Value::Bool(true));
    }
    let mut guides: Vec<String> = deps
        .config
        .guides
        .iter()
        .map(|path| expand_path(path, &deps.home))
        .collect();
    guides.extend(learned_guide(deps, &repo_key(r), scratch));
    if !guides.is_empty() {
        spec.insert("guides".into(), guides.to_json());
    }
    spec.insert("repo".into(), Value::String(format!("{}/{}", r.owner, r.repo)));
    spec.insert("diffPath".into(), diffs.diff_path.to_json());
    spec.insert("postDiffPath".into(), diffs.post_diff_path.to_json());
    spec.insert("label".into(), Value::String(format!("{}/{}#{}", r.owner, r.repo, r.number)));
    if let Value::Object(settings) = engine_settings(&deps.config).to_json() {
        for (key, value) in settings {
            spec.insert(key, value);
        }
    }
    let mut context = Map::new();
    context.insert("title".into(), pull.title.to_json());
    context.insert("description".into(), pull.body.to_json());
    if let Some(ci) = ci {
        context.insert("ci".into(), Value::String(ci.to_string()));
    }
    context.insert(
        "comments".into(),
        Value::Array(other_review_comments(review_comments, me)),
    );
    spec.insert("context".into(), Value::Object(context));
    if !lessons.is_empty() {
        spec.insert("lessons".into(), lessons.to_json());
    }
    if !earlier.is_empty() {
        spec.insert(
            "earlier".into(),
            Value::Array(earlier_spec_items(earlier, review_comments, me)),
        );
        if diffs.has_earlier_diff {
            spec.insert("earlierDiffPath".into(), diffs.earlier_diff_path.to_json());
        }
    }
    Value::Object(spec)
}
