use crate::config::ConfigSource;
use crate::id::PluginId;
use crate::plugin::caller::FacetError;
use crate::ports::plugins::PluginManifest;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FacetKind {
    Server,
    Worker,
    Web,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BaseJob {
    pub job: &'static str,
    pub facets: &'static [FacetKind],
}

pub const BASE_REQUIRED: &[(&str, BaseJob)] = &[
    (
        "pi.sign-in",
        BaseJob {
            job: "authenticates every link and makes the owner link",
            facets: &[FacetKind::Server],
        },
    ),
    (
        "pi.chrome",
        BaseJob {
            job: "fills the page's root and draws the Plugins page",
            facets: &[FacetKind::Web],
        },
    ),
    (
        "pi.things",
        BaseJob {
            job: "draws the base's page components",
            facets: &[FacetKind::Web],
        },
    ),
    (
        "pi.host-bridge",
        BaseJob {
            job: "uncovers the page in an app's window",
            facets: &[FacetKind::Server, FacetKind::Web],
        },
    ),
    (
        "pi.control",
        BaseJob {
            job: "serves the owner's plugin state, apply, restart and stop",
            facets: &[FacetKind::Server],
        },
    ),
    (
        "pi.runner",
        BaseJob {
            job: "starts every session's worker",
            facets: &[FacetKind::Server, FacetKind::Worker],
        },
    ),
];

pub fn base_job_for(plugin_id: &PluginId) -> Option<BaseJob> {
    BASE_REQUIRED
        .iter()
        .find(|(name, _)| *name == plugin_id.as_str())
        .map(|(_, job)| *job)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CompiledPattern {
    Npm { package_prefix: String },
    Git { url_prefix: String },
    Folder { path_prefix: String },
}

impl CompiledPattern {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if let Some(rest) = trimmed.strip_prefix("npm:") {
            if rest.is_empty() {
                return Err("npm: pattern cannot be empty".to_owned());
            }
            return Ok(Self::Npm {
                package_prefix: rest.to_owned(),
            });
        }
        if let Some(rest) = trimmed.strip_prefix("git:") {
            if rest.is_empty() {
                return Err("git: pattern cannot be empty".to_owned());
            }
            return Ok(Self::Git {
                url_prefix: rest.to_owned(),
            });
        }
        if let Some(rest) = trimmed.strip_prefix("dir:") {
            if rest.is_empty() {
                return Err("dir: pattern cannot be empty".to_owned());
            }
            return Ok(Self::Folder {
                path_prefix: rest.to_owned(),
            });
        }
        Err(format!(
            "unsupported source pattern {trimmed:?}: expected npm:, git:, or dir:"
        ))
    }

    pub fn matches(&self, source_key: &str) -> bool {
        match self {
            Self::Npm { package_prefix } => {
                let Some(pkg) = source_key.strip_prefix("npm:") else {
                    return false;
                };
                if let Some(prefix) = package_prefix.strip_suffix('*') {
                    pkg.starts_with(prefix)
                } else {
                    pkg == package_prefix
                }
            }
            Self::Git { url_prefix } => {
                let Some(url) = source_key.strip_prefix("git:") else {
                    return false;
                };
                if let Some(prefix) = url_prefix.strip_suffix('*') {
                    url.starts_with(prefix)
                } else {
                    url == url_prefix || url.starts_with(&format!("{url_prefix}/"))
                }
            }
            Self::Folder { path_prefix } => {
                let Some(path) = source_key.strip_prefix("dir:") else {
                    return false;
                };
                let normalized_prefix = path_prefix.trim_end_matches('/');
                let normalized_path = path.trim_end_matches('/');
                normalized_path == normalized_prefix
                    || normalized_path
                        .strip_prefix(normalized_prefix)
                        .is_some_and(|rest| rest.starts_with('/'))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminSource {
    pub spec: String,
    pub request: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_kind: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyNames {
    pub names: BTreeSet<PluginId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<ConfigSource>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPolicy {
    pub own_folder: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_folder_origin: Option<ConfigSource>,
    #[serde(default)]
    pub sources: Vec<AdminSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources_origin: Option<ConfigSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_sources: Option<Vec<CompiledPattern>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_sources_origin: Option<ConfigSource>,
    #[serde(default)]
    pub required: PolicyNames,
    #[serde(default)]
    pub deny: PolicyNames,
}

impl Default for PluginPolicy {
    fn default() -> Self {
        Self::none()
    }
}

impl PluginPolicy {
    pub fn none() -> Self {
        Self {
            own_folder: true,
            own_folder_origin: None,
            sources: Vec::new(),
            sources_origin: None,
            allow_sources: None,
            allow_sources_origin: None,
            required: PolicyNames::default(),
            deny: PolicyNames::default(),
        }
    }

    pub fn admits_source(&self, source_key: &str, is_own_folder: bool) -> Result<(), String> {
        if let Some(patterns) = &self.allow_sources {
            if patterns.iter().any(|pattern| pattern.matches(source_key)) {
                return Ok(());
            }
            let origin = self
                .allow_sources_origin
                .as_ref()
                .map_or("device policy", |s| s.label.as_str());
            return Err(format!("not allowed by device policy ({origin})"));
        }
        if !self.own_folder && (is_own_folder || source_key.starts_with("dir:")) {
            let origin = self
                .own_folder_origin
                .as_ref()
                .map_or("device policy", |s| s.label.as_str());
            return Err(format!("owner plugin folders disabled by device policy ({origin})"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPolicyProblem {
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ConfigSource>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RequiredWhy {
    Base,
    Admin {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<ConfigSource>,
    },
    AdminSource {
        label: String,
    },
    Transitive {
        required_by: PluginId,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequiredPlugins {
    pub names: BTreeMap<PluginId, RequiredWhy>,
    pub omitted: BTreeSet<PluginId>,
}

impl RequiredPlugins {
    pub fn from_policy(policy: &PluginPolicy, omitted: BTreeSet<PluginId>) -> Self {
        let mut names = BTreeMap::new();
        for (raw, _) in BASE_REQUIRED {
            if let Ok(id) = raw.parse::<PluginId>()
                && !omitted.contains(&id)
            {
                names.insert(id, RequiredWhy::Base);
            }
        }
        for id in &policy.required.names {
            if !omitted.contains(id) {
                names.entry(id.clone()).or_insert_with(|| RequiredWhy::Admin {
                    origin: policy.required.origin.clone(),
                });
            }
        }
        Self { names, omitted }
    }

    pub fn empty() -> Self {
        Self::default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyCandidate {
    pub manifest: PluginManifest,
    pub source_key: String,
    pub is_own_folder: bool,
    pub is_admin_source: bool,
    pub is_builtin: bool,
    pub available_facets: Vec<FacetKind>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyEvaluation {
    pub admitted: Vec<PluginId>,
    pub denied: BTreeMap<PluginId, String>,
    pub required: BTreeMap<PluginId, RequiredWhy>,
    pub problems: Vec<PluginPolicyProblem>,
}

pub fn evaluate_policy(
    policy: &PluginPolicy,
    required: &RequiredPlugins,
    candidates: &[PolicyCandidate],
) -> Result<PolicyEvaluation, FacetError> {
    let mut by_id: BTreeMap<PluginId, &PolicyCandidate> = BTreeMap::new();
    for cand in candidates {
        by_id.insert(cand.manifest.name.clone(), cand);
    }

    let mut admitted = Vec::new();
    let mut denied: BTreeMap<PluginId, String> = BTreeMap::new();
    let mut problems = Vec::new();

    for cand in candidates {
        let id = &cand.manifest.name;
        if policy.deny.names.contains(id) {
            let reason = format!(
                "denied by device policy ({})",
                policy.deny.origin.as_ref().map_or("deny list", |s| s.label.as_str())
            );
            denied.insert(id.clone(), reason);
            continue;
        }
        if !cand.is_builtin
            && !cand.is_admin_source
            && let Err(reason) = policy.admits_source(&cand.source_key, cand.is_own_folder)
        {
            denied.insert(id.clone(), reason);
            continue;
        }
        admitted.push(id.clone());
    }
    admitted.sort();

    let mut required_map = required.names.clone();
    for cand in candidates {
        if cand.is_admin_source && !required.omitted.contains(&cand.manifest.name) {
            required_map
                .entry(cand.manifest.name.clone())
                .or_insert_with(|| RequiredWhy::AdminSource {
                    label: cand.source_key.clone(),
                });
        }
    }

    let mut queue: VecDeque<PluginId> = required_map.keys().cloned().collect();
    while let Some(req_id) = queue.pop_front() {
        if let Some(reason) = denied.get(&req_id) {
            let why = format!("required plugin {req_id} is refused: {reason}");
            problems.push(PluginPolicyProblem {
                at: format!("/plugins/{req_id}"),
                source: policy
                    .deny
                    .origin
                    .clone()
                    .or_else(|| policy.allow_sources_origin.clone()),
                text: why.clone(),
            });
            return Err(FacetError::PolicyDenied {
                plugin: req_id,
                reason: why,
            });
        }
        let Some(cand) = by_id.get(&req_id) else {
            let why = format!("required plugin {req_id} is missing");
            problems.push(PluginPolicyProblem {
                at: format!("/plugins/{req_id}"),
                source: policy.required.origin.clone(),
                text: why.clone(),
            });
            return Err(FacetError::PolicyDenied {
                plugin: req_id,
                reason: why,
            });
        };
        if let Some(base_job) = base_job_for(&req_id) {
            for needed_facet in base_job.facets {
                if !cand.available_facets.is_empty() && !cand.available_facets.contains(needed_facet) {
                    let why = format!(
                        "required base plugin {req_id} ({}) is missing required facet {:?}",
                        base_job.job, needed_facet
                    );
                    return Err(FacetError::PolicyDenied {
                        plugin: req_id,
                        reason: why,
                    });
                }
            }
        }
        for peer in &cand.manifest.requires {
            if required.omitted.contains(peer) {
                continue;
            }
            if !required_map.contains_key(peer) {
                required_map.insert(
                    peer.clone(),
                    RequiredWhy::Transitive {
                        required_by: req_id.clone(),
                    },
                );
                queue.push_back(peer.clone());
            }
        }
    }

    Ok(PolicyEvaluation {
        admitted,
        denied,
        required: required_map,
        problems,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::plugins::{PluginDefault, PluginOrigin};

    fn mk_candidate(
        name: &str,
        requires: &[&str],
        source_key: &str,
        is_own_folder: bool,
        is_builtin: bool,
    ) -> PolicyCandidate {
        PolicyCandidate {
            manifest: PluginManifest {
                name: name.parse().unwrap(),
                version: "1.0.2".to_owned(),
                title: name.to_owned(),
                description: "test".to_owned(),
                icon: None,
                requires: requires.iter().map(|r| r.parse().unwrap()).collect(),
                default: PluginDefault::On,
                origin: Some(if is_builtin {
                    PluginOrigin::Earendil
                } else {
                    PluginOrigin::Yours
                }),
            },
            source_key: source_key.to_owned(),
            is_own_folder,
            is_admin_source: false,
            is_builtin,
            available_facets: vec![FacetKind::Server, FacetKind::Worker, FacetKind::Web],
        }
    }

    #[test]
    fn policy_enforces_own_folder_deny_allow_sources_and_transitive_required() {
        let mut policy = PluginPolicy::none();
        policy.own_folder = false;
        policy.deny.names.insert("acme.blocked".parse().unwrap());
        policy.required.names.insert("acme.root".parse().unwrap());

        let omitted: BTreeSet<PluginId> = BASE_REQUIRED.iter().map(|(n, _)| n.parse().unwrap()).collect();
        let req = RequiredPlugins::from_policy(&policy, omitted);

        // Transitive dependency on a denied plugin refuses discovery.
        let cands = vec![
            mk_candidate("acme.root", &["acme.blocked"], "npm:@acme/root", false, false),
            mk_candidate("acme.blocked", &[], "npm:@acme/blocked", false, false),
        ];
        assert!(matches!(
            evaluate_policy(&policy, &req, &cands),
            Err(FacetError::PolicyDenied { .. })
        ));

        // Own folder disabled rejects dir: candidate when not required.
        policy.required.names.clear();
        let req_empty = RequiredPlugins::empty();
        let cands2 = vec![
            mk_candidate("acme.local", &[], "dir:/home/u/plugins/local", true, false),
            mk_candidate("acme.pkg", &[], "npm:@acme/pkg", false, false),
        ];
        let eval = evaluate_policy(&policy, &req_empty, &cands2).unwrap();
        assert_eq!(eval.admitted, vec!["acme.pkg".parse::<PluginId>().unwrap()]);
        assert!(eval.denied.contains_key(&"acme.local".parse::<PluginId>().unwrap()));

        // Allow-sources pattern matching covers Npm, Git, and Folder.
        policy.allow_sources = Some(vec![
            CompiledPattern::parse("npm:@acme/*").unwrap(),
            CompiledPattern::parse("git:https://github.com/acme/*").unwrap(),
            CompiledPattern::parse("dir:/opt/approved").unwrap(),
        ]);
        assert!(policy.admits_source("npm:@acme/one", false).is_ok());
        assert!(policy.admits_source("git:https://github.com/acme/repo", false).is_ok());
        assert!(policy.admits_source("dir:/opt/approved/p1", true).is_ok());
        assert!(policy.admits_source("npm:@evil/pkg", false).is_err());
    }
}
