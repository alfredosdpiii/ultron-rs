//! Base environment isolation tests: session PATH, credential filtering, and `ULTRON_*` reads.

use std::sync::Arc;

use kernel::{HostHandler, Kernel, KernelOptions, Signal, Status};
use ultron_json::{JsonMap, JsonValue};

use crate::common::runtime_path;

fn handler() -> Arc<dyn HostHandler> {
    Arc::new(|_: &str, _: JsonMap, _: &Signal| Ok(JsonValue::Null))
}

fn options(base: &[(&str, &str)]) -> KernelOptions {
    let mut options = KernelOptions::new(env!("CARGO_MANIFEST_DIR"), runtime_path());
    options.base_env = Some(
        base.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    );
    options
}

#[test]
fn base_env_replaces_process_env() {
    let kernel = Kernel::new(
        options(&[
            ("PATH", "/w16f/session/bin"),
            ("W16F_SESSION_ONLY", "from-session"),
            ("W16F_API_TOKEN", "hidden"),
            (kernel::env::RLM_MAX_MEMORY_MB_ENV, "1234"),
            (kernel::env::RLM_MAX_CPU_SECONDS_ENV, "77"),
        ]),
        handler(),
    )
    .unwrap();
    assert_eq!(
        (kernel.limits().max_memory_mb, kernel.limits().max_cpu_seconds),
        (1234, 77)
    );
    let code = concat!(
        "import os\n",
        "(os.environ.get('PATH'), os.environ.get('W16F_SESSION_ONLY'), ",
        "'W16F_API_TOKEN' in os.environ, os.environ.get('CARGO_MANIFEST_DIR'), ",
        "os.environ['ULTRON_RLM_MAX_MEMORY_MB'], os.environ.get('ULTRON_IN_KERNEL'))",
    );
    let result = kernel.execute(code, None, None).unwrap();
    assert_eq!(result.status, Status::Ok, "{result:?}");
    assert_eq!(
        result.result.as_deref(),
        Some("('/w16f/session/bin', 'from-session', False, None, '1234', '1')")
    );
    kernel.shutdown();
}

#[test]
fn interpreter_comes_from_base_env() {
    let kernel = Kernel::new(
        options(&[(kernel::env::PYTHON_ENV, "/w16f/missing/python3")]),
        handler(),
    )
    .unwrap();
    let error = kernel.start().unwrap_err();
    assert!(
        error.message().starts_with("RLM kernel spawn failed"),
        "{error:?}"
    );
    kernel.shutdown();
}

#[test]
fn env_python_falls_back_to_system() {
    let set = |value: &'static str| {
        move |name: &str| (name == kernel::env::PYTHON_ENV).then(|| value.to_string())
    };
    assert_eq!(kernel::env::python(set("/opt/py")), "/opt/py");
    assert_eq!(kernel::env::python(set("")), "");
    let fallback = if cfg!(target_os = "linux") && std::path::Path::new("/usr/bin/python3").exists()
    {
        "/usr/bin/python3"
    } else {
        "python3"
    };
    assert_eq!(kernel::env::python(|_| None), fallback);
}
