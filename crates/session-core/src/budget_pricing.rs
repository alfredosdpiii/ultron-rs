//! Model prices for `budget.estimate` and the stop-line of workflow nodes (`delegation::estimate`): a unit's own
//! model, else its kind's default in this session, priced from the built-in catalog or models.json. A judge has no
//! catalog model (its backends are services): an unnamed one is priced at the first priced backend in `judge.provider`
//! (`subq` at `judge.subq.pricePerMTok` input / 0 output, or `jev` at `judge.jev.pricePerMTok`), else it stays
//! unpriced.

use crate::RunEnv as Env;
use crate::compose::Config;
use ai::Model;
use delegation::estimate::{Priced, Pricing, Rates};
use jsrt::sync;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn judge_pricing(judge: config::keys::JudgeSettings) -> Priced {
    for provider in &judge.providers {
        if provider == "subq" {
            return Priced {
                model: Some(judge.subq_model),
                rates: Some(Rates {
                    input: judge.subq_price_per_mtok,
                    output: 0.0,
                }),
            };
        }
        if provider == "jev"
            && let Some(price) = judge.jev_price_per_mtok
        {
            return Priced {
                model: Some(judge.model),
                rates: Some(Rates {
                    input: price,
                    output: price,
                }),
            };
        }
    }
    Priced::default()
}

/// Prices units of this session: a subagent defaults to `rlm.childModel`, a frame to `ULTRON_RLM_FRAME_MODEL` or
/// `rlm.frameModel` (as frames resolve them), and each of them and a completion to the session's model as it is now.
pub fn pricing(config: &Config, root_model: Arc<Mutex<Model>>) -> Pricing {
    let env = Env {
        cwd: config.cwd.clone(),
        home: config.home.clone(),
        var: config.var.clone(),
        package: PathBuf::new(),
    };
    let settings = config.settings_reader();
    let frame_env = config.frame_env.clone();
    Arc::new(move |kind: &str, model: Option<&str>| {
        let configured = || {
            let rlm = config::keys::rlm_model_settings(settings().global_settings());
            match kind {
                "child" => rlm.child_model,
                "frame" => config::env::env_model(&|key| frame_env.get(key).cloned(), config::env::RLM_FRAME_MODEL_ENV)
                    .or(rlm.frame_model),
                _ => None,
            }
        };
        let spec = match model {
            Some(model) => model.to_string(),
            None if kind == "judge" => {
                return judge_pricing(config::keys::judge_settings(settings().global_settings()));
            }
            None => match configured() {
                Some(model) => model,
                None => {
                    let root = sync::lock(&root_model).clone();
                    return Priced {
                        model: Some(format!("{}/{}", root.provider, root.id)),
                        rates: Some(Rates::of(&root)),
                    };
                }
            },
        };
        let found = spec
            .split_once('/')
            .and_then(|(provider, id)| crate::lane::catalog_model(provider, id, &env).ok());
        Priced {
            rates: found.as_ref().map(Rates::of),
            model: Some(spec),
        }
    })
}

#[cfg(test)]
#[allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]
mod tests {
    use super::*;

    /// A judge unit is priced at the first priced backend in `judge.provider`: SubQ by default
    /// (`judge.subq.pricePerMTok` input, 0 output), else Jev when configured, else unpriced.
    #[test]
    fn session_core_budget_prices_a_judge_unit_by_active_backend() {
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("agent");
        std::fs::create_dir_all(&agent).unwrap();
        let config_with = |judge: serde_json::Value| {
            std::fs::write(
                agent.join("settings.json"),
                serde_json::json!({"judge": judge}).to_string(),
            )
            .unwrap();
            let agent = agent.display().to_string();
            Config::from_env(&Env {
                cwd: dir.path().to_path_buf(),
                home: dir.path().to_path_buf(),
                var: Arc::new(move |key| (key == config::paths::ENV_AGENT_DIR).then(|| agent.clone())),
                package: PathBuf::new(),
            })
        };
        let root = Arc::new(Mutex::new(
            ai::models::builtin_models("anthropic").next().unwrap().clone(),
        ));
        let default_subq = pricing(&config_with(serde_json::json!({})), root.clone());
        assert_eq!(
            default_subq("judge", None),
            Priced {
                model: Some(config::keys::JUDGE_DEFAULT_SUBQ_MODEL.into()),
                rates: Some(Rates {
                    input: config::keys::JUDGE_DEFAULT_SUBQ_PRICE_PER_MTOK,
                    output: 0.0,
                }),
            }
        );
        let custom_subq = pricing(
            &config_with(serde_json::json!({"subq": {"model": "subq-snap-latest", "pricePerMTok": 0.08}})),
            root.clone(),
        );
        assert_eq!(
            custom_subq("judge", None),
            Priced {
                model: Some("subq-snap-latest".into()),
                rates: Some(Rates {
                    input: 0.08,
                    output: 0.0,
                }),
            }
        );
        let jev_first = pricing(
            &config_with(serde_json::json!({"provider": ["jev", "d1"], "jev": {"pricePerMTok": 0.4}})),
            root.clone(),
        );
        assert_eq!(
            jev_first("judge", None),
            Priced {
                model: Some(config::keys::JUDGE_DEFAULT_MODEL.into()),
                rates: Some(Rates {
                    input: 0.4,
                    output: 0.4
                }),
            }
        );
        let jev_ahead_of_subq_unpriced = pricing(
            &config_with(serde_json::json!({"provider": ["jev", "subq"]})),
            root.clone(),
        );
        assert_eq!(
            jev_ahead_of_subq_unpriced("judge", None),
            Priced {
                model: Some(config::keys::JUDGE_DEFAULT_SUBQ_MODEL.into()),
                rates: Some(Rates {
                    input: config::keys::JUDGE_DEFAULT_SUBQ_PRICE_PER_MTOK,
                    output: 0.0,
                }),
            }
        );
        let d1_only = pricing(
            &config_with(serde_json::json!({"provider": ["d1"], "jev": {"pricePerMTok": 0.4}})),
            root.clone(),
        );
        assert_eq!(d1_only("judge", None), Priced::default());
        let jev_only_unpriced = pricing(&config_with(serde_json::json!({"provider": ["jev"]})), root);
        assert_eq!(jev_only_unpriced("judge", None), Priced::default());
    }
}
