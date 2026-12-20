//! Thinking, mode, learning, autoreview-account, and model selection pickers for [`super::super::App`].

use super::super::*;

fn selectable(value: String, label: String, selected: bool, description: Option<String>) -> SelectItem {
    let display = if selected { format!("{label} (selected)") } else { label };
    SelectItem {
        value,
        label: display,
        description,
    }
}

fn learning_topic_item(topic: crate::learning_topics::TopicSummary) -> SelectItem {
    let label = if topic.active {
        format!("{} (active)", topic.topic)
    } else {
        topic.topic.clone()
    };
    let desc = if topic.due_count > 0 {
        format!("{}% mastery · {} review(s) due", topic.mastery_pct, topic.due_count)
    } else {
        format!("{}% mastery · up to date", topic.mastery_pct)
    };
    SelectItem {
        value: topic.topic,
        label,
        description: Some(desc),
    }
}

fn learning_start_items() -> Vec<SelectItem> {
    let choices = [
        (
            "beginner",
            "Beginner — teach me first",
            "Mental model + roadmap, teach concept 1 clearly with an example, then start the Socratic loop",
        ),
        (
            "hands-on",
            "Hands-on — build an example first",
            "Teach by walking through & running a tiny concrete example first, then Socratic checks",
        ),
        (
            "probe",
            "Familiar — quick diagnostic first",
            "3–5 short questions to map your exact edge, then drill your gaps",
        ),
        (
            "advanced",
            "Advanced — skip basics, probe hard",
            "Skip fundamentals, test edge cases & internals, and drill straight into bottlenecks",
        ),
    ];
    choices
        .into_iter()
        .map(|(value, label, desc)| SelectItem {
            value: value.to_string(),
            label: label.to_string(),
            description: Some(desc.to_string()),
        })
        .collect()
}

fn find_exact_model(models: &[ModelInfo], query: &str) -> Option<ModelInfo> {
    let lowered = query.to_lowercase();
    let matches: Vec<&ModelInfo> = models
        .iter()
        .filter(|model| {
            let full = format!("{}/{}", model.provider, model.id).to_lowercase();
            full == lowered || model.id.to_lowercase() == lowered
        })
        .collect();
    (matches.len() == 1).then(|| matches[0].clone())
}

impl App {
    /// `showError`: `Error: <message>` in the transcript.
    pub(in crate::app) fn thinking_command(&mut self, args: &str) {
        let levels = self.model.levels();
        if !args.is_empty() {
            self.apply_thinking_arg(args, &levels);
            return;
        }
        let items = levels
            .iter()
            .map(|level| {
                let desc = thinking_description(level).map(str::to_string);
                selectable(level.clone(), level.clone(), *level == self.thinking_level, desc)
            })
            .collect();
        let current = self.thinking_level.clone();
        self.open_selection("Select thinking level:", items, Some(&current), Purpose::Thinking);
    }

    fn apply_thinking_arg(&mut self, args: &str, levels: &[String]) {
        let target = args.to_lowercase();
        let Some(level) = levels.iter().find(|item| **item == target).cloned() else {
            let available = levels.join(", ");
            let msg = format!("Error: Unknown thinking level \"{args}\". Available levels: {available}.");
            self.status = msg;
            return;
        };
        self.set_thinking(&level);
        self.status = format!("Thinking level: {level}.");
    }

    pub(in crate::app) fn set_thinking(&mut self, level: &str) {
        self.send(LaneCommand::SetThinking(level.to_string()));
        self.thinking_level = level.to_string();
        self.update_editor_border();
    }

    /// `/mode` and `/engineering` act on the settings' mode, which the client reads.
    pub(in crate::app) fn request_mode(&mut self, request: crate::modes::ModeRequest) {
        self.mode_request = Some(request);
        self.send(LaneCommand::ReadMode);
    }

    pub(in crate::app) fn mode_read(&mut self, engineering: bool, orchestrator: bool, always_skills: Vec<String>) {
        use crate::modes::ModeRequest;
        match self.mode_request.take() {
            Some(ModeRequest::Picker) => self.open_mode_picker(engineering, orchestrator, always_skills),
            Some(ModeRequest::Status) => {
                let text = crate::modes::status(engineering, &always_skills);
                self.show_status(&text);
            }
            Some(ModeRequest::Set {
                engineering,
                orchestrator,
            }) => self.set_mode(engineering, orchestrator, &always_skills),
            None => {}
        }
    }

    fn open_mode_picker(&mut self, engineering: bool, orchestrator: bool, always_skills: Vec<String>) {
        let selected = crate::modes::current(engineering, orchestrator);
        let items = crate::modes::MODES
            .iter()
            .map(|mode| {
                selectable(
                    mode.id.to_string(),
                    mode.label.to_string(),
                    mode.id == selected.id,
                    Some(mode.description.to_string()),
                )
            })
            .collect();
        self.open_selection("Select mode:", items, Some(selected.id), Purpose::Mode(always_skills));
    }

    /// `/learning` (or `/learning switch`): pick a saved topic from `~/.ultron/learning/` or start a new one.
    pub(in crate::app) fn open_learning_picker(&mut self) {
        let dir = crate::learning_topics::learning_dir();
        let topics = dir.map_or_else(Default::default, |path| crate::learning_topics::list_topics(&path));
        let active_value = topics
            .iter()
            .find(|topic| topic.active)
            .map(|topic| topic.topic.clone());
        let mut items: Vec<SelectItem> = topics.into_iter().map(learning_topic_item).collect();
        items.push(SelectItem {
            value: crate::learning_topics::new_topic_sentinel().to_string(),
            label: "+ Start a new topic".to_string(),
            description: Some("Type `/learning <topic>` to start a new Socratic session".to_string()),
        });
        self.open_selection(
            "Select learning topic (~/.ultron/learning):",
            items,
            active_value.as_deref(),
            Purpose::LearningTopic,
        );
    }

    pub(in crate::app) fn handle_learning_topic_choice(&mut self, value: &str) {
        if value == crate::learning_topics::new_topic_sentinel() {
            self.editor.set_text("/learning ");
            self.show_status("Type a topic after `/learning ` and press Enter");
            return;
        }
        self.send_learning_prompt(&format!("switch {value}"));
    }

    /// `/learning <new-topic>`: pick how to start before sending the first prompt.
    pub(in crate::app) fn open_learning_start_picker(&mut self, topic: &str) {
        let title = format!("Start \"{topic}\" — how do you want to begin?");
        let purpose = Purpose::LearningStart(topic.to_string());
        self.open_selection(&title, learning_start_items(), Some("beginner"), purpose);
    }

    pub(in crate::app) fn handle_learning_start_choice(&mut self, topic: &str, mode: &str) {
        self.send_learning_prompt(&format!("--{mode} {topic}"));
    }

    /// `/autoreview on`: one account is reviewed as; with several, the user picks one or all of them.
    pub(in crate::app) fn autoreview_accounts(&mut self, accounts: Vec<(String, String)>) {
        match accounts.as_slice() {
            [] => self.show_status("No gh account is logged in: run gh auth login, then /autoreview on"),
            [(login, host)] => self.send(LaneCommand::Autoreview(AutoreviewRequest::On {
                accounts: None,
                reviewing_as: format!("{host}/{login}"),
            })),
            _ => self.open_autoreview_account_picker(accounts),
        }
    }

    fn open_autoreview_account_picker(&mut self, accounts: Vec<(String, String)>) {
        let mut items: Vec<SelectItem> = accounts
            .iter()
            .enumerate()
            .map(|(index, (login, host))| SelectItem {
                value: index.to_string(),
                label: format!("{login} ({host})"),
                description: None,
            })
            .collect();
        items.push(SelectItem {
            value: ALL_ACCOUNTS.into(),
            label: ALL_ACCOUNTS.into(),
            description: None,
        });
        let purpose = Purpose::AutoreviewAccount(accounts);
        self.open_selection("Review pull requests as", items, None, purpose);
    }

    /// Write the `engineering` and `orchestrator` settings; the session's next request renders in that mode.
    pub(in crate::app) fn set_mode(&mut self, engineering: bool, orchestrator: bool, always_skills: &[String]) {
        self.send(LaneCommand::SaveSetting {
            key: "engineering".into(),
            value: Value::Bool(engineering),
        });
        self.send(LaneCommand::SaveSetting {
            key: config::keys::ORCHESTRATOR_KEY.into(),
            value: Value::Bool(orchestrator),
        });
        self.show_status(&crate::modes::changed(engineering, orchestrator, always_skills));
    }

    /// Pi's Shift+Tab.
    pub(in crate::app) fn cycle_thinking(&mut self) {
        if !self.model.reasoning {
            self.show_status("Current model does not support thinking");
            return;
        }
        let levels = self.model.levels();
        if levels.len() < 2 {
            return;
        }
        let index = levels.iter().position(|level| *level == self.thinking_level);
        let next = levels[index.map_or(0, |pos| (pos + 1) % levels.len())].clone();
        self.set_thinking(&next);
        self.show_status(&format!("Thinking level: {next}"));
    }

    /// Pi's Ctrl+P / Shift+Ctrl+P.
    pub(in crate::app) fn cycle_model(&mut self, direction: isize) {
        let scope = self.scoped_ids.clone().unwrap_or_else(|| self.enabled_models.clone());
        let next = match next_model(&self.models, &self.model, direction, &scope) {
            Ok(model) => model.clone(),
            Err(error) => {
                self.show_status(error);
                return;
            }
        };
        self.send(LaneCommand::SelectModel {
            provider: next.provider.to_string(),
            id: next.id.to_string(),
        });
        let suffix = if next.reasoning && self.thinking_level != "off" {
            format!(" (thinking: {})", self.thinking_level)
        } else {
            String::new()
        };
        let name = if next.name.is_empty() { &next.id } else { &next.name };
        self.show_status(&format!("Switched to {name}{suffix}"));
        self.model = next;
    }

    /// What the settings selector answered (a key or a click).
    pub(in crate::app) fn model_command(&mut self, args: &str) {
        if !args.is_empty() {
            match find_exact_model(&self.models, args) {
                Some(model) => self.select_model(model),
                None => self.status = format!("Error: Unknown model: {args}"),
            }
            return;
        }
        let items: Vec<SelectItem> = self
            .models
            .iter()
            .map(|model| {
                let full_id = format!("{}/{}", model.provider, model.id);
                let is_current = model.provider == self.model.provider && model.id == self.model.id;
                selectable(full_id.clone(), model.name.clone(), is_current, Some(full_id))
            })
            .collect();
        let selected = format!("{}/{}", self.model.provider, self.model.id);
        self.open_selection("Select model:", items, Some(&selected), Purpose::Model);
    }

    pub(in crate::app) fn select_model(&mut self, model: ModelInfo) {
        self.send(LaneCommand::SelectModel {
            provider: model.provider.to_string(),
            id: model.id.to_string(),
        });
        self.status = format!("Selected {}/{}.", model.provider, model.id);
        self.model = model;
    }
}
