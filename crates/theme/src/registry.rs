//! In-memory and custom-directory theme registry (`setTheme`, `loadTheme`, theme listing).

use std::path::PathBuf;

use super::{
    ColorMode, Theme, assert_theme_name_is_valid, create_theme, fallback_theme,
    load_theme_from_path, load_theme_json,
};

/// A theme name and the file it came from (embedded built-ins and registered themes may have none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeInfo {
    pub name: String,
    pub path: Option<String>,
}

/// Caller-owned theme registry holding registered themes and the active theme.
pub struct ThemeRegistry {
    pub custom_dir: PathBuf,
    pub mode: ColorMode,
    registered: Vec<Theme>,
    current: Option<Theme>,
}

fn push_unique_theme(list: &mut Vec<ThemeInfo>, info: ThemeInfo) {
    if !list.iter().any(|existing| existing.name == info.name) {
        list.push(info);
    }
}

impl ThemeRegistry {
    pub fn new(custom_dir: PathBuf, mode: ColorMode) -> Self {
        ThemeRegistry {
            custom_dir,
            mode,
            registered: Vec::new(),
            current: None,
        }
    }

    /// Replace the in-memory themes; a name containing `/` fails (themes before it stay).
    pub fn set_registered_themes(&mut self, themes: Vec<Theme>) -> Result<(), String> {
        self.registered.clear();
        for theme in themes {
            let Some(name) = theme.name.clone() else {
                continue;
            };
            assert_theme_name_is_valid(&name)?;
            self.registered
                .retain(|existing| existing.name.as_deref() != Some(&name));
            self.registered.push(theme);
        }
        Ok(())
    }

    fn registered(&self, name: &str) -> Option<&Theme> {
        self.registered
            .iter()
            .find(|theme| theme.name.as_deref() == Some(name))
    }

    /// Built-ins, valid custom theme files, then registered themes; first name wins, sorted via
    /// ICU root locale collation.
    pub fn available_themes_with_paths(&self) -> Vec<ThemeInfo> {
        let mut result: Vec<ThemeInfo> = Vec::new();
        for name in ["dark", "light"] {
            push_unique_theme(
                &mut result,
                ThemeInfo {
                    name: name.into(),
                    path: None,
                },
            );
        }
        self.collect_custom_themes(&mut result);
        for theme in &self.registered {
            let Some(name) = &theme.name else {
                continue;
            };
            let info = ThemeInfo {
                name: name.clone(),
                path: theme.source_path.clone(),
            };
            push_unique_theme(&mut result, info);
        }

        result.sort_by(|lhs, rhs| jsrt::collate::locale_compare(&lhs.name, &rhs.name));
        result
    }

    fn collect_custom_themes(&self, result: &mut Vec<ThemeInfo>) {
        let Ok(entries) = std::fs::read_dir(&self.custom_dir) else {
            return;
        };
        let mut files: Vec<String> = entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.ends_with(".json"))
            .collect();
        files.sort();

        for file in files {
            let path = self.custom_dir.join(file);
            let Ok(Theme { name: Some(name), .. }) = load_theme_from_path(&path, self.mode) else {
                continue;
            };
            let info = ThemeInfo {
                name,
                path: Some(path.display().to_string()),
            };
            push_unique_theme(result, info);
        }
    }

    pub fn available_themes(&self) -> Vec<String> {
        self.available_themes_with_paths()
            .into_iter()
            .map(|info| info.name)
            .collect()
    }

    /// Load a registered theme, else a built-in or `<custom_dir>/<name>.json`.
    pub fn load_theme(&self, name: &str) -> Result<Theme, String> {
        if let Some(theme) = self.registered(name) {
            return Ok(theme.clone());
        }
        let json = load_theme_json(name, &self.custom_dir)?;
        create_theme(&json, self.mode, None)
    }

    /// Switch the active theme; on error fall back to `dark` and return the error message.
    pub fn set_theme(&mut self, name: &str) -> Result<(), String> {
        match self.load_theme(name) {
            Ok(theme) => {
                self.current = Some(theme);
                Ok(())
            }
            Err(err) => {
                self.current = Some(fallback_theme(self.mode));
                Err(err)
            }
        }
    }

    pub fn current(&self) -> Option<&Theme> {
        self.current.as_ref()
    }
}
