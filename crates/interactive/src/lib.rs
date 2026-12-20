//! Rust port of the interactive TUI of packages/coding-agent: the conversation components of
//! src/modes/interactive/components and the client TUI of src/experimental/client-tui*.ts (header, transcript,
//! editor, footer, slash commands, selectors) on the `tui` crate. It renders plain view data and talks to its
//! session through [`lane::LaneCommand`]s and [`lane::LaneEvent`]s; it never links the engine.

#[macro_use]
mod json_macro;
mod json_ext;

pub mod agent_hub;
pub mod api_key_login;
pub mod app;
pub mod autocomplete_sources;
pub mod bug_report;
pub mod changelog;
pub mod chat;
pub mod commands;
mod components;
pub mod copy_targets;
pub mod debug_log;
pub mod easter_eggs;
pub mod extension_dialogs;
pub mod footer_data;
pub mod header;
pub mod history;
pub mod history_search;
mod hub_frame;
pub mod image_convert;
pub mod inspection;
pub mod keybindings;
pub mod lane;
pub mod lane_watch;
pub mod learning_topics;
pub mod login_dialog;
pub mod model_hub;
pub mod modes;
pub mod notify;
pub mod outline;
pub mod qol;
pub mod render_settings;
pub mod retry;
pub mod rlm_cell;
pub mod rlm_highlight;
pub mod run;
pub mod scoped_models;
pub mod search_config;
pub mod selectors;
pub mod session_selector;
pub mod settings_selector;
pub mod startup_notices;
pub mod status_git;
pub mod status_line;
pub mod theme_setup;
pub mod transcript_picker;
pub mod transcript_search;
pub mod tree_selector;
pub mod trust_selector;
pub mod word_diff;

pub use components::*;
