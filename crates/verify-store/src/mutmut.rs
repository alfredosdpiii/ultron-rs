//! Diff-scoped Python mutation testing with mutmut 3.

use crate::StepResult;
use crate::tools::{MUTMUT, ResolvedCommand, resolve_tool};
use std::path::Path;
use std::process::{Command, Stdio};

/// mutmut 3 reads its arguments as mutant-name globs (`pkg.mod.x_func__mutmut_1`), not file paths.
pub fn mutmut_selectors(changed_files: &[String]) -> Vec<String> {
    changed_files
        .iter()
        .filter(|path| path.ends_with(".py") && !path.contains("test"))
        .map(|path| {
            let module = path.trim_end_matches(".py").replace('/', ".");
            let module = module.strip_prefix("src.").unwrap_or(&module);
            let module = module.strip_suffix(".__init__").unwrap_or(module);
            format!("{module}.x*")
        })
        .collect()
}

/// mutmut prints this once setup, the clean test run and the forced-fail check are done; any exit before it is a
/// setup failure that tested no mutant.
const MUTMUT_LOOP_STARTED: &str = "Running mutation testing";

/// Count survivors in the "Mutant results" list `mutmut run <names>` prints for exactly the mutants it was asked for.
pub fn count_surviving_mutants(stdout: &str) -> usize {
    stdout
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != "Mutant results")
        .filter(|line| line.starts_with('\u{1f641}'))
        .count()
}

fn first_error_line(stderr: &str, stdout: &str) -> String {
    let lines = || {
        stderr
            .lines()
            .chain(stdout.lines())
            .map(str::trim_end)
            .filter(|line| !line.is_empty() && !line.starts_with(char::is_whitespace))
    };
    lines()
        .find(|line| {
            let lower = line.to_lowercase();
            !line.starts_with("Traceback") && (lower.contains("error") || lower.contains("failed"))
        })
        .or_else(|| lines().next_back())
        .or_else(|| {
            stderr
                .lines()
                .chain(stdout.lines())
                .map(str::trim)
                .find(|line| !line.is_empty())
        })
        .unwrap_or("no output")
        .to_string()
}

fn mutmut_command(repo_root: &Path) -> Option<ResolvedCommand> {
    let python = repo_root.join(".venv/bin/python");
    let python = std::path::absolute(&python).unwrap_or(python);
    let has_mutmut = Command::new(&python)
        .args(["-c", "import mutmut"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if has_mutmut {
        return Some(ResolvedCommand {
            program: python.to_string_lossy().to_string(),
            prefix_args: vec!["-m".to_string(), "mutmut".to_string()],
        });
    }
    resolve_tool(&MUTMUT)
}

/// Run mutmut on the changed Python files in `workdir`, with `repo_root`'s own interpreter when it has mutmut.
pub fn run_python_mutation(repo_root: &Path, workdir: &Path, changed_files: &[String]) -> StepResult {
    let selectors = mutmut_selectors(changed_files);
    if selectors.is_empty() {
        return StepResult::Passed;
    }
    let Some(cmd_spec) = mutmut_command(repo_root) else {
        return StepResult::NotChecked("mutmut not installed and uvx unavailable".to_string());
    };
    let mut args = vec!["run".to_string()];
    args.extend(selectors);
    let out = match cmd_spec.command(&args, workdir).output() {
        Ok(out) => out,
        Err(err) => return StepResult::Failed(format!("spawn mutmut: {err}")),
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let survived = count_surviving_mutants(&stdout);
    if survived > 0 {
        return StepResult::Failed(format!("mutmut: {survived} surviving mutant(s)"));
    }
    match out.status.code() {
        Some(0) => StepResult::Passed,
        _ if !stdout.contains(MUTMUT_LOOP_STARTED) => StepResult::NotChecked(format!(
            "mutmut tested no mutant: {}",
            first_error_line(&String::from_utf8_lossy(&out.stderr), &stdout)
        )),
        code => StepResult::Failed(format!("mutmut exited {}", code.unwrap_or(1))),
    }
}
