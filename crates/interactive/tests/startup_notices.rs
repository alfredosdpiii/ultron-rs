//! The startup notices: replays fixtures/startup-notices.json, recorded from interactive-mode.ts
//! (`getChangelogForDisplay`, `showStartupNoticesIfNeeded`, `showNewVersionNotification`, `showWarning`,
//! `maybeWarnAboutAnthropicSubscriptionAuth`, the real methods over a bare host) by
//! fixtures/generate-startup-notices.mjs.

use crate::support::JsonExt;
use std::rc::Rc;

use interactive::startup_notices::{
    ANTHROPIC_SUBSCRIPTION_AUTH_WARNING, NewVersionNotice, WhatsNewNotice, changelog_for_display, warning_text,
    warns_about_subscription_auth,
};
use ultron_json::JsonValue as Value;
use theme::{ColorMode, Theme, builtin_theme_json, create_theme};
use tui::{Component, Text};

fn fixture() -> Value {
    ultron_json::parse(include_str!("../fixtures/startup-notices.json")).unwrap()
}

/// The fixture's sample CHANGELOG.md (generate-startup-notices.mjs `CHANGELOG`).
const CHANGELOG: &str = "# Changelog\n\n## [Unreleased]\n\n### Added\n- Pending work\n\n## [1.4.0] - 2026-10-01\n\n### Added\n- A [guide](docs/guide.md) for the `x` flag\n\n```\nultron --x\n```\n\n## [1.3.2] - 2026-09-20\n\n### Fixed\n- Fixed a crash ([#12](https://github.com/alfredosdpiii/ultron/issues/12))\n\n## [1.3.0] - 2026-09-01\n\n- Old news\n";

fn theme(name: &str) -> Rc<Theme> {
    let (name, mode) = name.split_once('-').unwrap();
    let mode = if mode == "truecolor" {
        ColorMode::Truecolor
    } else {
        ColorMode::Ansi256
    };
    Rc::new(create_theme(&builtin_theme_json(name).unwrap(), mode, None).unwrap())
}

fn lines(case: &Value) -> Vec<String> {
    case.at("lines")
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn interactive_startup_changelog_selection_matches_ts() {
    for case in fixture().at("changelog").as_array().unwrap() {
        let last = case.at("last").as_str();
        let shown = changelog_for_display(Some(CHANGELOG), last, "1.4.0", case.at("messages").as_u64().unwrap() > 0);
        assert_eq!(shown.markdown.as_deref(), case.at("markdown").as_str(), "{case}");
        // What the settings hold afterwards: the saved version, else what was there.
        let saved = shown.save.as_deref().or(last);
        assert_eq!(saved, case.at("saved").as_str(), "{case}");
    }
}

#[test]
fn interactive_startup_notices_render_like_ts() {
    let fixture = fixture();
    let markdown = fixture.at("changelog")
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c.at("last").as_str() == Some("1.3.0") && c.at("messages").as_u64() == Some(0))
        .unwrap().at("markdown")
        .as_str()
        .unwrap()
        .to_string();
    for case in fixture.at("render").as_array().unwrap() {
        let t = theme(case.at("theme").as_str().unwrap());
        let width = case.at("width").as_u64().unwrap() as usize;
        let got = match case.at("kind").as_str().unwrap() {
            "whats_new" => WhatsNewNotice {
                theme: t,
                markdown: markdown.clone(),
                collapse: case.at("collapse").as_bool() == Some(true),
                version: "1.4.0".into(),
                code_block_indent: case.at("codeBlockIndent").as_str().map(str::to_string),
                hyperlinks: false,
            }
            .render(width),
            "new_version" => {
                // The transcript's spacer, then the block.
                let mut out = vec![String::new()];
                out.extend(
                    NewVersionNotice {
                        theme: t,
                        version: case.at("version").as_str().unwrap().into(),
                        hyperlinks: case.at("hyperlinks").as_bool() == Some(true),
                    }
                    .render(width),
                );
                out
            }
            "warning" => {
                let mut out = vec![String::new()];
                out.extend(Text::new(&warning_text(&t, ANTHROPIC_SUBSCRIPTION_AUTH_WARNING), 1, 0, None).render(width));
                out
            }
            other => panic!("{other}"),
        };
        assert_eq!(got, lines(case), "{} {} at {width}", case.at("kind"), case.at("theme"));
    }
    assert_eq!(fixture.at("warning").as_str(), Some(ANTHROPIC_SUBSCRIPTION_AUTH_WARNING));
}

#[test]
fn interactive_subscription_auth_warning_decision_matches_ts() {
    for case in fixture().at("warnings").as_array().unwrap() {
        let enabled = case.at("settings").at("warnings").at("anthropicExtraUsage").as_bool() != Some(false);
        let warns = warns_about_subscription_auth(
            case.at("provider").as_str().unwrap(),
            enabled,
            case.at("authType").as_str(),
            case.at("apiKey").as_str(),
        );
        // TypeScript warns once however often it is asked.
        assert_eq!(case.at("shown").as_array().unwrap().len(), usize::from(warns), "{case}");
    }
}
