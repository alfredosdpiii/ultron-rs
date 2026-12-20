//! `review_api.post` tests run in a kernel cell with fake `git` and `gh`.

use std::sync::Arc;

use kernel::{HostHandler, Kernel, Signal, Status};
use ultron_json::{JsonMap, JsonValue};

use crate::common::{TempDir, runtime_path, test_options};

#[test]
fn review_post_sends_final_report_once() {
    let handler: Arc<dyn HostHandler> =
        Arc::new(|_: &str, _: JsonMap, _: &Signal| Ok(JsonValue::Null));
    let kernel = Kernel::new(
        test_options(env!("CARGO_MANIFEST_DIR"), runtime_path()),
        handler,
    )
    .unwrap();
    let directory = TempDir::new("kernel-review-post");
    let code = [
        "import json, review_api as r",
        &format!("d = {:?}", directory.path().display().to_string()),
        "git = r.Git(d, lambda argv, cwd, timeout: (0, d + '\\n', ''))",
        "args = dict(label='main', files=[], reviewers=[], confirmed=[], uncertain=[],",
        "            rejected=[], stats={}, not_checked=[], read_file=lambda name: None)",
        "review = r._finish(args, git, 7, True)",
        "bodies = []",
        "def gh(argv, cwd, timeout):",
        "    bodies.append(open(argv[-1]).read())",
        "    return (0, '', '')",
        "await r.post(review, confirm=True, runner=gh, which=lambda name: '/usr/bin/gh')",
        "try:",
        "    await r.post(review.path, confirm=True, pr=7, runner=gh,",
        "                 which=lambda name: '/usr/bin/gh')",
        "    second = 'posted again'",
        "except r.ReviewError as error:",
        "    second = str(error)",
        "print(json.dumps({'report': review.report, 'path': review.path, 'bodies': bodies,",
        "                  'second': second, 'pending': review.post_pending}))",
    ]
    .join("\n");
    let result = kernel.execute(&code, None, None).unwrap();
    assert_eq!(result.status, Status::Ok, "{result:?}");
    let out = ultron_json::parse(result.stdout.trim()).unwrap();
    let path = out.get("path").unwrap().as_str().unwrap();
    let report = out.get("report").unwrap().as_str().unwrap();
    assert!(report.contains(&format!("- Full report: {path}")), "{report}");
    assert!(
        report.contains("- Post pending: nothing has been posted to PR #7."),
        "{report}"
    );
    let bodies = out.get("bodies").unwrap().as_array().unwrap();
    assert_eq!(bodies.len(), 1, "posted once: {out}");
    let body = bodies[0].as_str().unwrap();
    assert!(body.starts_with("# Code review: main\n"), "{body}");
    assert!(!body.contains(path) && !body.contains("Full report"), "{body}");
    assert!(!body.contains("Post pending"), "{body}");
    assert_eq!(
        out.get("second").and_then(JsonValue::as_str),
        Some("this report was already posted to PR #7")
    );
    assert_eq!(out.get("pending").and_then(JsonValue::as_bool), Some(false));
}
