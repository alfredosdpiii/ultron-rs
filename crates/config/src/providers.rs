//! Provider ids and defaults that settings, the provider layer (`ai`) and
//! the TUI all name.

/// The Claude Code CLI provider (`ai::claude_code`).
pub const CLAUDE_CODE: &str = "claude-code";
/// The Claude subscription provider (`ai::claude_subscription`): the Rust root
/// under `--claude`; TypeScript has none.
pub const CLAUDE_SUBSCRIPTION: &str = "claude-subscription";
/// The opt-in Antigravity CLI provider (`agy`): never listed or chosen by
/// default, selected only as `antigravity-cli/<id>`.
pub const ANTIGRAVITY_CLI: &str = "antigravity-cli";
/// Kimi For Coding: the footer marks its cost `(sub)` whatever the runtime reports.
pub const KIMI_CODING: &str = "kimi-coding";
/// The Claude Code model of the root, of claude subagents and of frames.
pub const CLAUDE_CODE_DEFAULT_MODEL: &str = "claude-opus-5-5";
pub const CLAUDE_CODE_DEFAULT_REF: &str = "claude-code/claude-opus-5-5";

/// The Claude Code CLI provider's API (`claude-code-cli`).
pub const CLAUDE_CODE_API: &str = "claude-code-cli";

/// Models with Anthropic's own ids that answer only to their full
/// `<provider>/<id>` reference.
pub fn full_reference_only(provider: &str, api: &str) -> bool {
    api == CLAUDE_CODE_API || provider == CLAUDE_SUBSCRIPTION
}

/// Claude Code and the Claude subscription: responses carrying Claude Code usage.
pub fn runs_claude_code(provider: &str) -> bool {
    provider == CLAUDE_CODE || provider == CLAUDE_SUBSCRIPTION
}
