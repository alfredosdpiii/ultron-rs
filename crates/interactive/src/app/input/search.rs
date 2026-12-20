//! `/search` TUI picker and mode handlers.

use super::super::{App, Purpose};
use tui::select::SelectItem;

impl App {
    /// `/search`: pick native web search routing mode or inspect supported providers.
    pub(super) fn open_search_picker(&mut self) {
        let current = crate::search_config::config_path(self.home.as_deref())
            .map_or_else(Default::default, |path| crate::search_config::load(&path));
        let selected = if !current.enabled {
            "off".to_string()
        } else {
            current.mode
        };
        let items = vec![
            SelectItem {
                value: "auto".to_string(),
                label: "Auto (native + DuckDuckGo fallback)".to_string(),
                description: Some(
                    "Use active provider's native search (Claude Code, Codex, Antigravity, Anthropic, OpenAI, Google, xAI, ZAI), fallback to DDG"
                        .to_string(),
                ),
            },
            SelectItem {
                value: "native".to_string(),
                label: "Native only".to_string(),
                description: Some(
                    "Only use the active provider's native search backend; error instead of falling back".to_string(),
                ),
            },
            SelectItem {
                value: "ddg".to_string(),
                label: "DuckDuckGo only".to_string(),
                description: Some("Always use DuckDuckGo HTML search + built-in HTTP fetch".to_string()),
            },
            SelectItem {
                value: "off".to_string(),
                label: "Off".to_string(),
                description: Some("Disable web.search and web.fetch".to_string()),
            },
            SelectItem {
                value: "providers".to_string(),
                label: "Show supported providers".to_string(),
                description: Some(format!("Current provider: {}", self.model.provider)),
            },
        ];
        self.open_selection(
            &format!("Web search routing (active provider: {}):", self.model.provider),
            items,
            Some(&selected),
            Purpose::SearchMode,
        );
    }

    pub(in crate::app) fn handle_search_mode_choice(&mut self, value: &str) {
        let Some(path) = crate::search_config::config_path(self.home.as_deref()) else {
            self.show_status("Cannot resolve ~/.ultron/search-config.json (HOME unset)");
            return;
        };
        let mut settings = crate::search_config::load(&path);
        match value {
            "providers" => {
                self.show_status(crate::search_config::NATIVE_PROVIDERS_SUMMARY);
                return;
            }
            "status" | "config" => {
                self.show_status(&crate::search_config::format_status(&settings, &self.model.provider));
                return;
            }
            "on" => settings.enabled = true,
            "off" => settings.enabled = false,
            "auto" | "native" | "ddg" => {
                settings.enabled = true;
                settings.mode = value.to_string();
            }
            _ => {
                self.show_status("Usage: /search [on|off|auto|native|ddg|providers|status]");
                return;
            }
        }
        match crate::search_config::save(&path, &settings) {
            Ok(()) => self.show_status(&crate::search_config::format_status(&settings, &self.model.provider)),
            Err(err) => self.show_status(&err),
        }
    }
}
