//! Themes in `themes/`, and the ones the page has without a file.

use std::collections::BTreeMap;
use std::fs;

use serde::{Deserialize, Serialize};

use super::disk::read_capped;
use super::names::{is_css_value, is_slug, is_token_name, truncate};
use super::{MAX_ENTRIES, MAX_JSON, WebDir};

/// One theme from `themes/`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ThemeInfo {
    pub id: String,
    pub name: String,
    /// `light` or `dark`: which built-in palette the tokens are laid over.
    pub mode: String,
    pub tokens: BTreeMap<String, String>,
    pub terminal: BTreeMap<String, String>,
    pub error: Option<String>,
}

impl WebDir {
    pub(crate) fn themes(&self) -> Vec<ThemeInfo> {
        let dir = self.root.join("themes");
        let mut themes = Vec::new();
        let Ok(entries) = fs::read_dir(&dir) else {
            return themes;
        };
        let mut names: Vec<String> = entries
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter_map(|name| name.strip_suffix(".json").map(str::to_owned))
            .filter(|id| is_slug(id))
            .collect();
        names.sort();
        names.truncate(MAX_ENTRIES);
        for id in names {
            let mut theme = ThemeInfo {
                name: id.clone(),
                id: id.clone(),
                mode: "dark".to_owned(),
                tokens: BTreeMap::new(),
                terminal: BTreeMap::new(),
                error: None,
            };
            match read_capped(&dir.join(format!("{id}.json")), MAX_JSON) {
                Ok(Some(text)) => match serde_json::from_str::<ThemeFile>(&text) {
                    Ok(file) => {
                        if let Some(name) = file.name.filter(|name| !name.trim().is_empty()) {
                            theme.name = truncate(name.trim(), 60);
                        }
                        if file.mode.as_deref() == Some("light") {
                            theme.mode = "light".to_owned();
                        }
                        theme.tokens = file
                            .tokens
                            .into_iter()
                            .filter(|(key, value)| is_token_name(key) && is_css_value(value))
                            .collect();
                        theme.terminal = file
                            .terminal
                            .into_iter()
                            .filter(|(key, value)| is_slug(key) && is_css_value(value))
                            .collect();
                    }
                    Err(error) => theme.error = Some(format!("{id}.json: {error}")),
                },
                Ok(None) => continue,
                Err(error) => theme.error = Some(error.to_string()),
            }
            themes.push(theme);
        }
        themes
    }

    pub(super) fn is_known_theme(&self, theme: &str) -> bool {
        BUILT_IN_THEMES.contains(&theme)
            || self
                .root
                .join("themes")
                .join(format!("{theme}.json"))
                .is_file()
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct ThemeFile {
    pub(super) name: Option<String>,
    mode: Option<String>,
    tokens: BTreeMap<String, String>,
    terminal: BTreeMap<String, String>,
}

/// The themes the page has without a file.
const BUILT_IN_THEMES: [&str; 8] = [
    "system", "light", "dark", "midnight", "daylight", "fjord", "ember", "paper",
];

#[cfg(test)]
mod tests {
    use crate::remote::web::test_support::{dir, write};

    #[test]
    fn themes_keep_only_safe_tokens() {
        let (_temp, web) = dir();
        write(
            &web,
            "themes/sea.json",
            r##"{"name":"Sea","mode":"light","tokens":{"--bg":"#fff","--x":"red;}*{","bg":"#000",
                "--img":"url(http://x)"},"terminal":{"background":"#001122","bad key":"#fff"}}"##,
        );
        let themes = web.themes();
        assert_eq!(themes.len(), 1);
        assert_eq!(themes[0].mode, "light");
        assert_eq!(themes[0].tokens.len(), 1);
        assert_eq!(themes[0].terminal.len(), 1);
    }
}
