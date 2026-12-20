//! The `claude-code` provider (`packages/ai/src/providers/claude-code.ts`): model calls run
//! through the user's installed, logged-in `claude` CLI in headless mode (the `claude-code-cli`
//! API, [`crate::claude_code_cli`]).

pub use ai_catalog::claude_code::{
    API, AUTH_SOURCE, MODELS, NAME, PROVIDER, REQUEST_KEY, configured, find_cli,
};
