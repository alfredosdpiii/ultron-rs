#![forbid(unsafe_code)]

use roam_server::generation::{RegistryBenchConfig, run_registry_bench};
use roam_server::http::{AdmissionBenchConfig, run_admission_bench};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mode = std::env::args().nth(1);
    match mode.as_deref() {
        Some("admission") => run_admission_mode(),
        None | Some("registry") => run_registry_mode(),
        Some(other) => {
            eprintln!("unknown benchmark mode `{other}` (expected `registry` or `admission`)");
            ExitCode::FAILURE
        }
    }
}

fn run_registry_mode() -> ExitCode {
    match run_registry_bench(RegistryBenchConfig::default()) {
        Ok(report) => match serde_json::to_string_pretty(&report) {
            Ok(rendered) => {
                println!("{rendered}");
                if report.gate_pass {
                    ExitCode::SUCCESS
                } else {
                    eprintln!(
                        "p95 {:.4} ms exceeded gate cap {:?} ms",
                        report.p95_ms, report.gate_p95_cap_ms
                    );
                    ExitCode::FAILURE
                }
            }
            Err(err) => {
                eprintln!("failed to serialize benchmark report: {err}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("benchmark execution failed: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_admission_mode() -> ExitCode {
    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("failed to build tokio runtime: {err}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run_admission_bench(AdmissionBenchConfig::standard())) {
        Ok(report) => match serde_json::to_string_pretty(&report) {
            Ok(rendered) => {
                println!("{rendered}");
                if report.gate_pass {
                    ExitCode::SUCCESS
                } else {
                    eprintln!(
                        "admission p95 {:.4} ms exceeded gate cap {:.1} ms (http_ok={}, ws_ok={})",
                        report.p95_ms, report.gate_p95_cap_ms, report.http_ok, report.ws_ok
                    );
                    ExitCode::FAILURE
                }
            }
            Err(err) => {
                eprintln!("failed to serialize admission benchmark report: {err}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("admission benchmark execution failed: {err}");
            ExitCode::FAILURE
        }
    }
}
