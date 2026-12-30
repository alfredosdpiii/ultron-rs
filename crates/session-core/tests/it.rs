//! This crate's integration tests as one test binary: each `tests/*.rs` file is a module of it, so the tests link
//! once rather than once per file. A file that re-runs or exits its own test binary (`current_exe`,
//! `process::exit`) stays a test binary of its own in Cargo.toml. `crates/workspace-checks` keeps both lists whole.
#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]

// Support modules are declared here, once; the files reach them through `crate::`.

#[path = "../../cli/tests/executable_support/mod.rs"]
mod executable_support;
#[path = "../../mcp/tests/support/fake_proxy.rs"]
mod fake_proxy;
#[path = "graph_fakes.rs"]
mod graph_fakes;
#[path = "../../kernel-apis/tests/common/mod.rs"]
mod kernel_apis_common;
#[path = "../../memorantado/tests/support/fake.rs"]
mod memorantado_fake;
#[path = "observer.rs"]
mod observer;
mod p_session_support;
mod reopen_support;

#[path = "agent_hub_ops.rs"]
mod agent_hub_ops;
#[path = "agents_children.rs"]
mod agents_children;
#[path = "async_events.rs"]
mod async_events;
#[path = "async_events_actor.rs"]
mod async_events_actor;
#[path = "async_events_fuzz.rs"]
mod async_events_fuzz;
#[path = "auto_compaction.rs"]
mod auto_compaction;
#[path = "auto_refine.rs"]
mod auto_refine;
#[path = "budget_gate.rs"]
mod budget_gate;
#[path = "budget_line.rs"]
mod budget_line;
#[path = "cell_file_changes.rs"]
mod cell_file_changes;
#[path = "checkpoints.rs"]
mod checkpoints;
#[path = "clock_format.rs"]
mod clock_format;
#[path = "clock_lanes.rs"]
mod clock_lanes;
#[path = "code_skill_env.rs"]
mod code_skill_env;
#[path = "codex_sockets.rs"]
mod codex_sockets;
#[path = "compaction_cancel.rs"]
mod compaction_cancel;
#[path = "context_images.rs"]
mod context_images;
#[path = "context_reminder.rs"]
mod context_reminder;
#[path = "continue_from.rs"]
mod continue_from;
#[path = "contract_restart.rs"]
mod contract_restart;
#[path = "copilot_models.rs"]
mod copilot_models;
#[path = "custom_models.rs"]
mod custom_models;
#[path = "diagram_api.rs"]
mod diagram_api;
#[path = "diagram_contrast.rs"]
mod diagram_contrast;
#[path = "diagram_mermaid.rs"]
mod diagram_mermaid;
#[path = "durable_journal_conformance.rs"]
mod durable_journal_conformance;
#[path = "engineering_mode.rs"]
mod engineering_mode;
#[path = "event_masking.rs"]
mod event_masking;
#[path = "format_version.rs"]
mod format_version;
#[path = "frame_models.rs"]
mod frame_models;
#[path = "frame_traces.rs"]
mod frame_traces;
#[path = "goal_lanes.rs"]
mod goal_lanes;
#[path = "graph_mirror.rs"]
mod graph_mirror;
#[path = "graph_module.rs"]
mod graph_module;
#[path = "guard_stats_pool.rs"]
mod guard_stats_pool;
#[path = "header_env.rs"]
mod header_env;
#[path = "idle_kernel_count.rs"]
mod idle_kernel_count;
#[path = "idle_queue.rs"]
mod idle_queue;
#[path = "images_api.rs"]
mod images_api;
#[path = "initial_model.rs"]
mod initial_model;
#[path = "judge_api.rs"]
mod judge_api;
#[path = "keep_going.rs"]
mod keep_going;
#[path = "kept_contracts.rs"]
mod kept_contracts;
#[path = "kernel_pool_wired.rs"]
mod kernel_pool_wired;
#[path = "knowledge_api.rs"]
mod knowledge_api;
#[path = "lane_run_hints.rs"]
mod lane_run_hints;
#[path = "loki_log.rs"]
mod loki_log;
#[path = "loki_log_lines.rs"]
mod loki_log_lines;
#[path = "loki_notice.rs"]
mod loki_notice;
#[path = "loki_project_python_session.rs"]
mod loki_project_python_session;
#[path = "lsp_diagnostics.rs"]
mod lsp_diagnostics;
#[path = "lsp_write.rs"]
mod lsp_write;
#[path = "mcp_gateway.rs"]
mod mcp_gateway;
#[path = "mcp_proxy.rs"]
mod mcp_proxy;
#[path = "memory_pointers.rs"]
mod memory_pointers;
#[path = "model_auth.rs"]
mod model_auth;
#[path = "model_refresh.rs"]
mod model_refresh;
#[path = "module_values.rs"]
mod module_values;
#[path = "navigation_journal.rs"]
mod navigation_journal;
#[path = "next_run.rs"]
mod next_run;
#[path = "nudge_and_image_budget.rs"]
mod nudge_and_image_budget;
#[path = "persona.rs"]
mod persona;
#[path = "playbook_route.rs"]
mod playbook_route;
#[path = "prompt_budget.rs"]
mod prompt_budget;
#[path = "prompt_schedules.rs"]
mod prompt_schedules;
#[path = "protected_profile.rs"]
mod protected_profile;
#[path = "provider_headers.rs"]
mod provider_headers;
#[path = "provider_routes.rs"]
mod provider_routes;
#[path = "queued_identity.rs"]
mod queued_identity;
#[path = "recovery.rs"]
mod recovery;
#[path = "request_auth_env.rs"]
mod request_auth_env;
#[path = "request_key.rs"]
mod request_key;
#[path = "request_keys.rs"]
mod request_keys;
#[path = "request_settings.rs"]
mod request_settings;
#[path = "request_stream_options.rs"]
mod request_stream_options;
#[path = "request_trace.rs"]
mod request_trace;
#[path = "result_footer.rs"]
mod result_footer;
#[path = "retry_reopen.rs"]
mod retry_reopen;
#[path = "review_command.rs"]
mod review_command;
#[path = "services_gates_fixture.rs"]
mod services_gates_fixture;
#[path = "services_hook_and_values.rs"]
mod services_hook_and_values;
#[path = "services_kernel_fixture.rs"]
mod services_kernel_fixture;
#[path = "services_local_fixture.rs"]
mod services_local_fixture;
#[path = "services_project_refinements.rs"]
mod services_project_refinements;
#[path = "session_env_cancel.rs"]
mod session_env_cancel;
#[path = "session_features.rs"]
mod session_features;
#[path = "session_resources.rs"]
mod session_resources;
#[path = "session_stats.rs"]
mod session_stats;
#[path = "session_stats_run.rs"]
mod session_stats_run;
#[path = "sessions_api.rs"]
mod sessions_api;
#[path = "shared_memory.rs"]
mod shared_memory;
#[path = "situational_skills.rs"]
mod situational_skills;
#[path = "skill_runs_api.rs"]
mod skill_runs_api;
#[path = "snapshot_key_store.rs"]
mod snapshot_key_store;
#[path = "spawn_contracts.rs"]
mod spawn_contracts;
#[path = "spawn_two_restarts.rs"]
mod spawn_two_restarts;
#[path = "stats_wiring.rs"]
mod stats_wiring;
#[path = "stream_fold.rs"]
mod stream_fold;
#[path = "subscription_models.rs"]
mod subscription_models;
#[path = "swarm_ops.rs"]
mod swarm_ops;
#[path = "tool_arguments.rs"]
mod tool_arguments;
#[path = "turn_guard.rs"]
mod turn_guard;
#[path = "view_image_tool.rs"]
mod view_image_tool;
#[path = "view_images_trust.rs"]
mod view_images_trust;
#[path = "worker_settings_live.rs"]
mod worker_settings_live;
#[path = "worktree_shell.rs"]
mod worktree_shell;

#[path = "pbt_session_core.rs"]
mod pbt_session_core;
#[path = "storage_port_conformance.rs"]
mod storage_port_conformance;
#[path = "storage_port_memory_replay.rs"]
mod storage_port_memory_replay;
