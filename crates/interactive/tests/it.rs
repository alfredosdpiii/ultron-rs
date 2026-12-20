//! This crate's integration tests as one test binary: each `tests/*.rs` file is a module of it, so the tests link
//! once rather than once per file. A file that re-runs or exits its own test binary (`current_exe`,
//! `process::exit`) stays a test binary of its own in Cargo.toml. `crates/workspace-checks` keeps both lists whole.
#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]

// Support modules are declared here, once; the files reach them through `crate::`.

#[macro_use]
#[path = "../src/json_macro.rs"]
mod json_macro;
#[path = "support/latch.rs"]
mod latch;
mod support;

#[path = "agent_hub.rs"]
mod agent_hub;
#[path = "agent_hub_actions.rs"]
mod agent_hub_actions;
#[path = "app.rs"]
mod app;
#[path = "autocomplete_sources.rs"]
mod autocomplete_sources;
#[path = "bug_report.rs"]
mod bug_report;
#[path = "changelog.rs"]
mod changelog;
#[path = "commands.rs"]
mod commands;
#[path = "conversation_parity.rs"]
mod conversation_parity;
#[path = "copy_targets.rs"]
mod copy_targets;
#[path = "diagram_display_images.rs"]
mod diagram_display_images;
#[path = "easter_eggs.rs"]
mod easter_eggs;
#[path = "extension_ui.rs"]
mod extension_ui;
#[path = "footer_data.rs"]
mod footer_data;
#[path = "fullscreen_viewport.rs"]
mod fullscreen_viewport;
#[path = "history_search.rs"]
mod history_search;
#[path = "inspection.rs"]
mod inspection;
#[path = "keybindings_file.rs"]
mod keybindings_file;
#[path = "keybindings_reload.rs"]
mod keybindings_reload;
#[path = "link_click.rs"]
mod link_click;
#[path = "link_hover.rs"]
mod link_hover;
#[path = "mcp_dialog_theme.rs"]
mod mcp_dialog_theme;
#[path = "model_hub.rs"]
mod model_hub;
#[path = "mouse_surfaces.rs"]
mod mouse_surfaces;
#[path = "next_model.rs"]
mod next_model;
#[path = "notify.rs"]
mod notify;
#[path = "outline.rs"]
mod outline;
#[path = "p_tui.rs"]
mod p_tui;
#[path = "qol.rs"]
mod qol;
#[path = "qol_keys.rs"]
mod qol_keys;
#[path = "qol_parity.rs"]
mod qol_parity;
#[path = "radius_recovery.rs"]
mod radius_recovery;
#[path = "render_settings.rs"]
mod render_settings;
#[path = "restore_files.rs"]
mod restore_files;
#[path = "retry.rs"]
mod retry;
#[path = "rlm_highlight.rs"]
mod rlm_highlight;
#[path = "split_images.rs"]
mod split_images;
#[path = "startup_env_fallbacks.rs"]
mod startup_env_fallbacks;
#[path = "startup_notices.rs"]
mod startup_notices;
#[path = "startup_notices_app.rs"]
mod startup_notices_app;
#[path = "status_line.rs"]
mod status_line;
#[path = "terminal_debug.rs"]
mod terminal_debug;
#[path = "terminal_input.rs"]
mod terminal_input;
#[path = "theme_follow.rs"]
mod theme_follow;
#[path = "theme_osc11.rs"]
mod theme_osc11;
#[path = "tool_images.rs"]
mod tool_images;
#[path = "transcript_picker.rs"]
mod transcript_picker;
#[path = "transcript_search.rs"]
mod transcript_search;
#[path = "trust_debug.rs"]
mod trust_debug;
#[path = "ui_slots.rs"]
mod ui_slots;
