use kernel::{EchoHandler, HostHandler, Signal};
use kernel_apis::scoped_host::{
    CapabilityGate, OutputHandleRegistry, ScopeIdentity, ScopedCapability, ScopedHostHandler, classify_callback,
    is_blocked_env_key, scrub_kernel_environment,
};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

struct TestGate {
    active_epoch: AtomicU64,
    revoked: AtomicBool,
    allowed: RwLock<HashSet<ScopedCapability>>,
}

impl TestGate {
    fn new(epoch: u64, caps: &[ScopedCapability]) -> Self {
        Self {
            active_epoch: AtomicU64::new(epoch),
            revoked: AtomicBool::new(false),
            allowed: RwLock::new(caps.iter().copied().collect()),
        }
    }
}

impl CapabilityGate for TestGate {
    fn check_scope(&self, scope: &ScopeIdentity) -> Result<(), String> {
        if self.revoked.load(Ordering::Acquire) {
            return Err("scope revoked".to_owned());
        }
        let current = self.active_epoch.load(Ordering::Acquire);
        if scope.epoch != current {
            return Err(format!("epoch mismatch: got {}, active {}", scope.epoch, current));
        }
        Ok(())
    }

    fn authorize(
        &self,
        _scope: &ScopeIdentity,
        capability: ScopedCapability,
        kind: &str,
        _payload: &Map<String, Value>,
    ) -> Result<(), String> {
        let guard = self.allowed.read().unwrap();
        if !guard.contains(&capability) {
            return Err(format!("capability {} denied for {}", capability.as_str(), kind));
        }
        Ok(())
    }
}

struct CountingInner {
    calls: AtomicU64,
}

impl HostHandler for CountingInner {
    fn handle(&self, kind: &str, payload: Map<String, Value>, signal: &Signal) -> Result<Value, String> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        EchoHandler.handle(kind, payload, signal)
    }
}

#[test]
fn scoped_host_classifies_all_callback_families() {
    assert_eq!(classify_callback("bash"), ScopedCapability::Command);
    assert_eq!(classify_callback("shell.run"), ScopedCapability::Command);
    assert_eq!(classify_callback("command.exec"), ScopedCapability::Command);
    assert_eq!(classify_callback("read"), ScopedCapability::FileRead);
    assert_eq!(classify_callback("files.after_read"), ScopedCapability::FileRead);
    assert_eq!(classify_callback("write"), ScopedCapability::FileWrite);
    assert_eq!(classify_callback("edit"), ScopedCapability::FileWrite);
    assert_eq!(classify_callback("files.before_write"), ScopedCapability::FileWrite);
    assert_eq!(classify_callback("infer"), ScopedCapability::Model);
    assert_eq!(classify_callback("model.complete"), ScopedCapability::Model);
    assert_eq!(classify_callback("spawn"), ScopedCapability::Child);
    assert_eq!(classify_callback("child.spawn"), ScopedCapability::Child);
    assert_eq!(classify_callback("tool.call"), ScopedCapability::Tool);
    assert_eq!(classify_callback("output.read"), ScopedCapability::OutputHandle);
    assert_eq!(classify_callback("custom.unknown"), ScopedCapability::Other);
}

#[test]
fn scoped_host_fences_epoch_revocation_and_cancel_with_zero_inner_calls() {
    let gate = Arc::new(TestGate::new(
        1,
        &[
            ScopedCapability::Command,
            ScopedCapability::FileRead,
            ScopedCapability::FileWrite,
            ScopedCapability::Model,
            ScopedCapability::Child,
        ],
    ));
    let inner = Arc::new(CountingInner {
        calls: AtomicU64::new(0),
    });
    let handles = Arc::new(OutputHandleRegistry::new());
    let cancelled = Arc::new(AtomicBool::new(false));
    let handler = ScopedHostHandler::new(
        ScopeIdentity::new("sess-a", 1),
        Arc::clone(&gate) as Arc<dyn CapabilityGate>,
        Arc::clone(&inner) as Arc<dyn HostHandler>,
        handles,
        Arc::clone(&cancelled),
    );
    let sig = Signal::new();

    let ok = handler.handle("bash", Map::new(), &sig);
    assert!(ok.is_ok());
    assert_eq!(inner.calls.load(Ordering::Relaxed), 1);

    gate.active_epoch.store(2, Ordering::Release);
    let err = handler.handle("files.before_write", Map::new(), &sig).unwrap_err();
    assert!(err.contains("rlm_epoch_fenced"), "unexpected err: {err}");
    assert_eq!(inner.calls.load(Ordering::Relaxed), 1);

    gate.active_epoch.store(1, Ordering::Release);
    handler.cancel();
    let err = handler.handle("model.infer", Map::new(), &sig).unwrap_err();
    assert!(err.contains("rlm_cancelled"), "unexpected err: {err}");
    assert_eq!(inner.calls.load(Ordering::Relaxed), 1);

    cancelled.store(false, Ordering::Release);
    sig.abort("cancelled in test");
    let err = handler.handle("child.spawn", Map::new(), &sig).unwrap_err();
    assert!(err.contains("rlm_cancelled"), "unexpected err: {err}");
    assert_eq!(inner.calls.load(Ordering::Relaxed), 1);
}

#[test]
fn scoped_host_enforces_receiver_scoped_output_handles() {
    let gate_a = Arc::new(TestGate::new(1, &[ScopedCapability::OutputHandle]));
    let gate_b = Arc::new(TestGate::new(1, &[ScopedCapability::OutputHandle]));
    let handles = Arc::new(OutputHandleRegistry::new());
    let sig = Signal::new();

    let handler_a = ScopedHostHandler::new(
        ScopeIdentity::new("sess-a", 1),
        gate_a,
        Arc::new(EchoHandler),
        Arc::clone(&handles),
        Arc::new(AtomicBool::new(false)),
    );
    let handler_b = ScopedHostHandler::new(
        ScopeIdentity::new("sess-b", 1),
        gate_b,
        Arc::new(EchoHandler),
        Arc::clone(&handles),
        Arc::new(AtomicBool::new(false)),
    );

    let mut create_payload = Map::new();
    create_payload.insert("content".into(), json!("secret session A output"));
    let created = handler_a.handle("output.create", create_payload, &sig).unwrap();
    let handle_id = created["handleId"].as_str().unwrap().to_owned();

    let mut read_payload = Map::new();
    read_payload.insert("handleId".into(), json!(handle_id));
    let read_a = handler_a.handle("output.read", read_payload.clone(), &sig).unwrap();
    assert_eq!(read_a["content"], "secret session A output");

    let read_b = handler_b.handle("output.read", read_payload, &sig).unwrap_err();
    assert!(read_b.contains("output_handle_denied"), "unexpected err: {read_b}");
    let list_b = handler_b.handle("output.list", Map::new(), &sig).unwrap();
    assert_eq!(list_b["handles"].as_array().unwrap().len(), 0);
}

#[test]
fn scoped_host_scrubs_secrets_and_provider_keys_from_kernel_env() {
    let raw = vec![
        ("PATH", "/usr/bin:/bin"),
        ("HOME", "/work/session-a"),
        ("OPENAI_API_KEY", "sk-live-secret"),
        ("ANTHROPIC_API_KEY", "sk-ant-secret"),
        ("GEMINI_API_KEY", "gm-secret"),
        ("ROAM_VAULT_MASTER_KEY", "vault-secret"),
        ("PI_SESSION_WORKER_TOKEN", "worker-tok"),
        ("CUSTOM_SECRET_VALUE", "nope"),
        ("AWS_SECRET_ACCESS_KEY", "aws-nope"),
        ("LANG", "C.UTF-8"),
        ("PYTHONUTF8", "1"),
    ];
    let scrubbed = scrub_kernel_environment(raw, &["OPENAI_API_KEY", "SAFE_CUSTOM_VAR"]);
    let keys: HashSet<&str> = scrubbed.iter().map(|(k, _)| k.as_str()).collect();
    assert!(keys.contains("PATH"));
    assert!(keys.contains("HOME"));
    assert!(keys.contains("LANG"));
    assert!(keys.contains("PYTHONUTF8"));
    assert!(!keys.contains("OPENAI_API_KEY"));
    assert!(!keys.contains("ANTHROPIC_API_KEY"));
    assert!(!keys.contains("GEMINI_API_KEY"));
    assert!(!keys.contains("ROAM_VAULT_MASTER_KEY"));
    assert!(!keys.contains("PI_SESSION_WORKER_TOKEN"));
    assert!(!keys.contains("CUSTOM_SECRET_VALUE"));
    assert!(!keys.contains("AWS_SECRET_ACCESS_KEY"));
    assert!(is_blocked_env_key("OPENAI_API_KEY"));
    assert!(is_blocked_env_key("ROAM_BEARER_TOKEN"));
    assert!(!is_blocked_env_key("PATH"));
}
