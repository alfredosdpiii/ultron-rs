use crate::generation::manager::GenerationManager;
use crate::generation::sqlite_tx::SqliteFacetStore;
use roam_core::PluginId;
use roam_core::plugin::{BaseBuildFingerprint, CallContext, FacetError};
use roam_core::ports::plugins::{
    CallId, CapabilityDescriptor, CapabilityKind, Offers, PluginDefault, PluginManifest, PluginOrigin,
};
use roam_plugins::runtime::{BuiltInServerRuntimeFacet, FnServerCallable, RegisterServerCtx};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

pub const DEFAULT_BENCH_CALLS: usize = 10_000;
pub const DEFAULT_BENCH_WARMUP: usize = 500;
pub const DEFAULT_P95_CAP_MS: f64 = 1.0;

#[derive(Clone, Debug)]
pub struct RegistryBenchConfig {
    pub calls: usize,
    pub warmup: usize,
    pub cap_p95_ms: Option<f64>,
}

impl Default for RegistryBenchConfig {
    fn default() -> Self {
        Self {
            calls: DEFAULT_BENCH_CALLS,
            warmup: DEFAULT_BENCH_WARMUP,
            cap_p95_ms: Some(DEFAULT_P95_CAP_MS),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RegistryBenchReport {
    pub calls: usize,
    pub iterations: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub min_ms: f64,
    pub max_ms: f64,
    pub gate_p95_cap_ms: Option<f64>,
    pub gate_pass: bool,
}

struct BenchServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for BenchServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Bench Facet".to_owned(),
            description: "In-process benchmark facet".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "bench.echo".to_owned(),
            version: 1,
            fingerprint: "bench-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "ping".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "bench.echo",
            "ping",
            true,
            |_call_ctx, _tx, args| Ok(args),
        )))?;
        Ok(Offers {
            contracts: vec![cap],
            routes: Vec::new(),
            registries: Vec::new(),
        })
    }
}

fn percentile_ms(sorted_ns: &[u64], pct: f64) -> f64 {
    if sorted_ns.is_empty() {
        return 0.0;
    }
    let idx = ((sorted_ns.len() - 1) as f64 * pct).round() as usize;
    let clamped = idx.min(sorted_ns.len() - 1);
    sorted_ns[clamped] as f64 / 1_000_000.0
}

pub fn run_registry_bench(config: RegistryBenchConfig) -> Result<RegistryBenchReport, FacetError> {
    let store = Arc::new(SqliteFacetStore::open_in_memory()?);
    let build = BaseBuildFingerprint::from_base_files(env!("CARGO_PKG_VERSION"), BTreeMap::new());
    let manager = GenerationManager::new(store, build);

    let facet_id: PluginId = "pi.bench".parse().map_err(|err| FacetError::ManifestInvalid {
        plugin: None,
        reason: format!("invalid bench plugin id: {err}"),
    })?;
    let caller_id: PluginId = "pi.control".parse().map_err(|err| FacetError::ManifestInvalid {
        plugin: None,
        reason: format!("invalid caller plugin id: {err}"),
    })?;

    let generation = manager.activate_generation(vec![Arc::new(BenchServerFacet { id: facet_id })])?;
    let handle = manager.resolve("bench.echo", "ping")?;
    let payload = json!({ "seq": 1 });

    for i in 0..config.warmup {
        let ctx = CallContext::trusted(CallId(i as u64 + 1), caller_id.clone(), generation);
        let _ = manager.invoke(&handle, &ctx, payload.clone())?;
    }

    let mut samples_ns = Vec::with_capacity(config.calls);
    for i in 0..config.calls {
        let ctx = CallContext::trusted(CallId((config.warmup + i + 1) as u64), caller_id.clone(), generation);
        let start = Instant::now();
        let _ = manager.invoke(&handle, &ctx, payload.clone())?;
        let elapsed_ns = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
        samples_ns.push(elapsed_ns);
    }

    samples_ns.sort_unstable();
    let p50_ms = percentile_ms(&samples_ns, 0.50);
    let p95_ms = percentile_ms(&samples_ns, 0.95);
    let p99_ms = percentile_ms(&samples_ns, 0.99);
    let min_ms = samples_ns.first().copied().unwrap_or(0) as f64 / 1_000_000.0;
    let max_ms = samples_ns.last().copied().unwrap_or(0) as f64 / 1_000_000.0;
    let gate_pass = config.cap_p95_ms.is_none_or(|cap| p95_ms <= cap);

    Ok(RegistryBenchReport {
        calls: config.calls,
        iterations: config.calls,
        p50_ms,
        p95_ms,
        p99_ms,
        min_ms,
        max_ms,
        gate_p95_cap_ms: config.cap_p95_ms,
        gate_pass,
    })
}
