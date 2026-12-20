//! The counters of a session whose root agent lives outside Ultron: Claude Code calling `rlm` over MCP
//! (session-worker.ts `new SessionStatsRecorder({ root: external === undefined ? "lane" : "external" })`).

use crate::json_ext::JsonExt;
use super::SessionStats;
use jsrt::sync;


impl SessionStats {
    /// Count this session as one whose root is `root` (`external` for Claude Code). Called before
    /// [`SessionStats::attach`], it is the root the stored document takes; nothing is saved until a counter changes.
    pub fn set_root(&self, root: &str) {
        sync::lock(&self.shared.state).document.set("root", json!(root));
    }
}
