[package]
name = "repo"
edition = "v0.13.3"
version = "0.1.0"

[dependencies]
ael = { path = ".gen/ael" }
packs = { path = ".gen/packs" }

[ael]
ignore = ["apps/workbench/vite.config.ts", "crates/agent/fixtures/**", "crates/ai/fixtures/**", "crates/chord-delta/fixtures/**", "crates/claude-root/fixtures/**", "crates/cli/fixtures/**", "crates/client/fixtures/**", "crates/compaction/fixtures/**", "crates/config/fixtures/**", "crates/daemon/fixtures/**", "crates/delegation/fixtures/**", "crates/diagram/fixtures/**", "crates/durable/fixtures/**", "crates/harness/fixtures/**", "crates/hindsight/fixtures/**", "crates/host/fixtures/**", "crates/inference/fixtures/**", "crates/interactive/fixtures/**", "crates/jsrt/fixtures/**", "crates/kernel-apis/fixtures/**", "crates/kernel/fixtures/**", "crates/lanes/fixtures/**", "crates/mcp/fixtures/**", "crates/protocol/fixtures/**", "crates/resources/fixtures/**", "crates/review/fixtures/**", "crates/rlm-views/fixtures/**", "crates/sandbox/fixtures/**", "crates/server/fixtures/**", "crates/services/fixtures/**", "crates/session-core/fixtures/**", "crates/session-file/fixtures/**", "crates/session-journal/fixtures/**", "crates/telemetry/fixtures/**", "crates/theme/fixtures/**", "crates/tui/fixtures/**"]
