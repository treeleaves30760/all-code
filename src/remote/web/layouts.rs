//! Layouts in `layouts/` (and the 2.8 `packages/`): reading, saving,
//! applying and resetting them.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::config::atomic_write;

use super::catalog::CatalogKind;
use super::disk::{is_plain_file, json_ids, read_capped};
use super::names::{is_hex_colour, is_slug, is_theme_name, truncate};
use super::settings::{
    Background, Density, Layout, LookRestore, TerminalOverride, WebSettings, settings_text,
};
use super::{CUSTOM_FILES, MAX_ENTRIES, MAX_JSON, WebDir};

/// A layout: a set of mods with where their widgets go, and the look
/// around them - theme, background, density, the terminal's font. Lives in
/// `layouts/<id>.json`; 2.8 called it a package and kept it in
/// `packages/<id>.json`, which is still read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct LayoutDef {
    pub name: String,
    pub description: String,
    pub version: Option<String>,
    pub author: Option<String>,
    /// Mods the layout needs turned on.
    pub mods: Vec<String>,
    pub theme: Option<String>,
    pub accent: Option<String>,
    pub density: Option<Density>,
    pub background: Option<Background>,
    pub layout: Option<Layout>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal: Option<TerminalOverride>,
}

impl LayoutDef {
    pub(super) fn clamp(mut self, id: &str) -> Self {
        self.name = truncate(self.name.trim(), 60);
        if self.name.is_empty() {
            self.name = id.to_owned();
        }
        self.description = truncate(self.description.trim(), 400);
        self.version = self.version.map(|value| truncate(&value, 24));
        self.author = self.author.map(|value| truncate(&value, 60));
        self.mods.retain(|id| is_slug(id));
        self.mods.sort();
        self.mods.dedup();
        self.theme = self.theme.filter(|theme| is_theme_name(theme));
        self.accent = self.accent.filter(|accent| is_hex_colour(accent));
        self.background = self.background.map(Background::clamp);
        self.layout = self.layout.map(Layout::clamp);
        self.terminal = self.terminal.and_then(TerminalOverride::clamp);
        self
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LayoutInfo {
    pub id: String,
    #[serde(flatten)]
    pub def: LayoutDef,
    /// Read from the 2.8 `packages/` folder rather than `layouts/`.
    pub legacy: bool,
    pub error: Option<String>,
    /// The file is byte for byte the one alc ships under this id; a repo's
    /// `cockpit.json` is not official because of its name.
    pub official: bool,
}

/// The two folders a layout is read from, the one written first.
const LAYOUT_DIRS: [&str; 2] = ["layouts", "packages"];

/// A mod a layout names that came from elsewhere and has not been turned on.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct ReviewMod {
    pub id: String,
    /// Where it was installed from: the `SOURCE` file's line.
    pub source: String,
}

/// What applying a layout did.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Applied {
    /// False when nothing was changed: the layout names mods from elsewhere
    /// (`review`) and the request did not say to turn them on.
    pub applied: bool,
    pub settings: WebSettings,
    /// Official mods it needed that were installed for it.
    pub installed: Vec<String>,
    /// Mods it names that are neither installed nor official.
    pub missing: Vec<String>,
    /// Mods it names that were installed from elsewhere and are off. Without
    /// `enable_mods` the layout is not applied at all - half a skin is worse
    /// than none - and with it these are what was switched on.
    pub review: Vec<ReviewMod>,
    /// Whether a script was turned on or off, so open pages need a reload.
    pub reload: bool,
}

impl WebDir {
    /// Every layout in `layouts/` and the 2.8 `packages/`, one entry per
    /// id (`layouts/` wins), sorted by id.
    pub(crate) fn layouts(&self) -> Vec<LayoutInfo> {
        let mut ids: Vec<String> = LAYOUT_DIRS
            .iter()
            .flat_map(|dir| json_ids(&self.root.join(dir)))
            .collect();
        ids.sort();
        ids.dedup();
        ids.truncate(MAX_ENTRIES);
        ids.into_iter()
            .map(|id| {
                let legacy = self
                    .layout_path(&id)
                    .is_some_and(|(dir, _)| dir == "packages");
                let official = !legacy && self.is_official_layout(&id);
                match self.load_layout(&id) {
                    Ok(def) => LayoutInfo {
                        id,
                        def,
                        legacy,
                        error: None,
                        official,
                    },
                    Err(error) => LayoutInfo {
                        def: LayoutDef {
                            name: id.clone(),
                            ..LayoutDef::default()
                        },
                        id,
                        legacy,
                        error: Some(format!("{error:#}")),
                        official: false,
                    },
                }
            })
            .collect()
    }

    /// Which folder holds layout `id`, and the file.
    pub(super) fn layout_path(&self, id: &str) -> Option<(&'static str, PathBuf)> {
        LAYOUT_DIRS.iter().find_map(|dir| {
            let path = self.root.join(dir).join(format!("{id}.json"));
            is_plain_file(&path).then_some((*dir, path))
        })
    }

    pub(crate) fn load_layout(&self, id: &str) -> Result<LayoutDef> {
        if !is_slug(id) {
            bail!("`{id}` is not a layout id");
        }
        let Some((dir, path)) = self.layout_path(id) else {
            bail!("there is no layouts/{id}.json");
        };
        let Some(text) = read_capped(&path, MAX_JSON)? else {
            bail!("there is no {dir}/{id}.json");
        };
        let def: LayoutDef =
            serde_json::from_str(&text).with_context(|| format!("{dir}/{id}.json"))?;
        Ok(def.clamp(id))
    }

    /// Writes a layout the page (or a person) put together. Always to
    /// `layouts/`, where it then wins over a `packages/` file of that id.
    pub(crate) fn save_layout(&self, id: &str, body: &[u8]) -> Result<LayoutDef> {
        if !is_slug(id) {
            bail!("`{id}` is not a layout id ([a-z0-9_-], up to 48)");
        }
        if body.len() as u64 > MAX_JSON {
            bail!("a layout is at most 64 KiB");
        }
        let def: LayoutDef = serde_json::from_slice(body).context("not a layout")?;
        let def = def.clamp(id);
        let mut text = serde_json::to_string_pretty(&def)?;
        text.push('\n');
        fs::create_dir_all(self.root.join("layouts"))?;
        atomic_write(
            &self.root.join("layouts").join(format!("{id}.json")),
            text.as_bytes(),
            false,
        )?;
        Ok(def)
    }

    /// Deletes layout `id` from whichever folders hold it. Removing the
    /// active one first goes back to Default, so its mods do not linger.
    pub(crate) fn remove_layout(&self, id: &str) -> Result<()> {
        if !is_slug(id) {
            bail!("`{id}` is not a layout id");
        }
        let paths: Vec<PathBuf> = LAYOUT_DIRS
            .iter()
            .map(|dir| self.root.join(dir).join(format!("{id}.json")))
            .filter(|path| is_plain_file(path))
            .collect();
        if paths.is_empty() {
            bail!("there is no layouts/{id}.json");
        }
        let (settings, error) = self.load_settings();
        if error.is_none() && settings.active_layout.as_deref() == Some(id) {
            self.reset_layout()?;
        }
        for path in paths {
            fs::remove_file(&path)
                .with_context(|| format!("could not remove {}", path.display()))?;
        }
        Ok(())
    }

    /// Makes a layout the page's.
    ///
    /// 1. Mods the previous layout switched on that this one does not name
    ///    go off again.
    /// 2. Its mods go on (official ones it needs are installed); the ones
    ///    that were off are remembered in `layoutMods`.
    /// 3. It takes the theme, accent, density, widget layout, background and
    ///    terminal font, and becomes `activeLayout`.
    ///
    /// A mod it names that came from elsewhere and is off is code nobody has
    /// switched on yet. Unless `enable_mods` says the person read it, the
    /// layout is not applied at all and `review` lists them: half a skin -
    /// the theme without the CSS that makes it readable - is worse than none.
    pub(crate) fn apply_layout(&self, id: &str, enable_mods: bool) -> Result<Applied> {
        let _lock = self.settings_lock()?;
        let def = self.load_layout(id)?;
        let (mut settings, error) = self.load_settings();
        if let Some(error) = error {
            bail!("{error}; fix settings.json first (alc remote web check)");
        }
        let mut applied = Applied::default();
        let mut to_install = Vec::new();
        for mod_id in &def.mods {
            if self.root.join("mods").join(mod_id).is_dir() {
                let off = settings.disabled_mods.iter().any(|off| off == mod_id);
                if off && !self.is_trusted_mod(mod_id) {
                    applied.review.push(ReviewMod {
                        id: mod_id.clone(),
                        source: self.mod_source(mod_id),
                    });
                }
            } else if self.catalog_has(CatalogKind::Mod, mod_id) {
                to_install.push(mod_id.clone());
            } else {
                applied.missing.push(mod_id.clone());
            }
        }
        if !applied.review.is_empty() && !enable_mods {
            applied.settings = settings;
            return Ok(applied);
        }
        let before = self.running_scripts(&settings);
        // What the previous layout switched on and this one does not want.
        let mut layout_mods: Vec<String> = Vec::new();
        for mod_id in std::mem::take(&mut settings.layout_mods) {
            if def.mods.contains(&mod_id) {
                layout_mods.push(mod_id);
            } else if self.root.join("mods").join(&mod_id).is_dir()
                && !settings.disabled_mods.contains(&mod_id)
            {
                settings.disabled_mods.push(mod_id);
            }
        }
        // Installed only once the settings are known to fit (below).
        for mod_id in &to_install {
            settings.disabled_mods.retain(|off| off != mod_id);
            layout_mods.push(mod_id.clone());
        }
        for mod_id in &def.mods {
            if applied.missing.contains(mod_id) {
                continue;
            }
            if settings.disabled_mods.iter().any(|off| off == mod_id) {
                settings.disabled_mods.retain(|off| off != mod_id);
                layout_mods.push(mod_id.clone());
            }
        }
        settings.layout_mods = layout_mods;
        // The person's own look, kept once, from before any layout.
        if settings.active_layout.is_none() || settings.layout_restore.is_none() {
            settings.layout_restore = Some(LookRestore {
                theme: settings.theme.clone(),
                accent: settings.accent.clone(),
                density: settings.density,
            });
        }
        let restore = settings.layout_restore.clone();
        let mut theme_to_install = None;
        match &def.theme {
            Some(theme) => {
                if !self.is_known_theme(theme) && self.catalog_has(CatalogKind::Theme, theme) {
                    theme_to_install = Some(theme.clone());
                }
                settings.theme = theme.clone();
            }
            None => {
                if let Some(restore) = &restore {
                    settings.theme = restore.theme.clone();
                }
            }
        }
        settings.accent = match (&def.accent, &def.theme) {
            (Some(accent), _) => Some(accent.clone()),
            // A theme of its own brings its own accent.
            (None, Some(_)) => None,
            (None, None) => restore.as_ref().and_then(|restore| restore.accent.clone()),
        };
        settings.density = def
            .density
            .or(restore.as_ref().map(|restore| restore.density))
            .unwrap_or(settings.density);
        settings.layout = def.layout.clone().unwrap_or_default();
        settings.layout.explicit = true;
        settings.background = def.background.clone().unwrap_or_default();
        settings.layout_terminal = def.terminal.clone();
        settings.active_layout = Some(id.to_owned());
        let settings = settings.clamp();
        // All or nothing: settings that will not fit are refused before a
        // single file is installed, and if the write still fails, what this
        // apply installed goes again - an official mod left behind would be
        // on (it is in no `disabledMods`) and in no `layoutMods` either.
        settings_text(&settings)?;
        let mut installed_paths = Vec::new();
        let outcome = (|| -> Result<()> {
            for mod_id in &to_install {
                self.copy_official(CatalogKind::Mod, mod_id, false)?;
                installed_paths.push(self.root.join("mods").join(mod_id));
                applied.installed.push(mod_id.clone());
            }
            if let Some(theme) = &theme_to_install {
                self.copy_official(CatalogKind::Theme, theme, false)?;
                installed_paths.push(self.root.join("themes").join(format!("{theme}.json")));
            }
            self.write_settings(&settings)
        })();
        if let Err(error) = outcome {
            for path in installed_paths {
                if path.is_dir() {
                    fs::remove_dir_all(&path).ok();
                } else {
                    fs::remove_file(&path).ok();
                }
            }
            return Err(error);
        }
        // Off counts as much as on: a script that stopped being wanted is
        // still running in every open page until it reloads.
        applied.reload = self.running_scripts(&settings) != before;
        applied.applied = true;
        applied.settings = settings;
        Ok(applied)
    }

    /// Default: no layout. Switches off what layouts switched on, gives the
    /// person their own theme, accent and density back, and puts the
    /// widgets, background and terminal back to alc's own.
    pub(crate) fn reset_layout(&self) -> Result<Applied> {
        let _lock = self.settings_lock()?;
        let (mut settings, error) = self.load_settings();
        if let Some(error) = error {
            bail!("{error}; fix settings.json first (alc remote web check)");
        }
        let before = self.running_scripts(&settings);
        for mod_id in std::mem::take(&mut settings.layout_mods) {
            if self.root.join("mods").join(&mod_id).is_dir()
                && !settings.disabled_mods.contains(&mod_id)
            {
                settings.disabled_mods.push(mod_id);
            }
        }
        if let Some(restore) = settings.layout_restore.take() {
            settings.theme = restore.theme;
            settings.accent = restore.accent;
            settings.density = restore.density;
        }
        settings.active_layout = None;
        settings.layout_terminal = None;
        settings.layout = Layout::default();
        settings.background = Background::default();
        let settings = settings.clamp();
        self.write_settings(&settings)?;
        Ok(Applied {
            applied: true,
            reload: self.running_scripts(&settings) != before,
            settings,
            ..Applied::default()
        })
    }

    /// The ids of enabled mods with a script.
    fn running_scripts(&self, settings: &WebSettings) -> Vec<String> {
        self.mods(settings)
            .into_iter()
            .filter(|info| info.enabled && info.has_js)
            .map(|info| info.id)
            .collect()
    }

    /// Whether `layouts/<id>.json` is the file alc ships under that id.
    fn is_official_layout(&self, id: &str) -> bool {
        let shipped = format!("examples/layouts/{id}.json");
        let Some((_, text)) = CUSTOM_FILES.iter().find(|(path, _)| *path == shipped) else {
            return false;
        };
        read_capped(
            &self.root.join("layouts").join(format!("{id}.json")),
            MAX_JSON,
        )
        .ok()
        .flatten()
        .is_some_and(|on_disk| on_disk == *text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::web::settings::CursorStyle;
    use crate::remote::web::test_support::{dir, write};

    #[test]
    fn a_layout_round_trips_and_reports_mods_it_cannot_find() {
        let (_temp, web) = dir();
        let saved = web
            .save_layout(
                "mine",
                br#"{"name":"Mine","mods":["ghost","../x"],"theme":"fjord",
                    "layout":{"slots":{"bar":[{"widget":"ghost/w"}]}},
                    "terminal":{"fontSize":99,"fontFamily":"x;}","cursorStyle":"bar"}}"#,
            )
            .unwrap();
        assert_eq!(saved.mods, vec!["ghost".to_owned()]);
        let terminal = saved.terminal.clone().unwrap();
        assert_eq!(terminal.font_size, Some(28));
        assert_eq!(terminal.font_family, None);
        assert_eq!(terminal.cursor_style, Some(CursorStyle::Bar));
        assert!(web.root().join("layouts/mine.json").is_file());
        assert_eq!(web.layouts().len(), 1);
        let applied = web.apply_layout("mine", false).unwrap();
        assert_eq!(applied.missing, vec!["ghost".to_owned()]);
        assert_eq!(applied.settings.theme, "fjord");
        assert_eq!(applied.settings.layout_terminal, saved.terminal);
        assert!(web.save_layout("../x", b"{}").is_err());
        web.remove_layout("mine").unwrap();
        assert!(web.layouts().is_empty());
        let (settings, _) = web.load_settings();
        assert_eq!(settings.active_layout, None);
        assert_eq!(settings.layout_terminal, None);
        assert_eq!(
            settings.theme, "system",
            "removing the active one goes back to Default"
        );
    }

    #[test]
    fn layouts_and_packages_live_side_by_side() {
        let (_temp, web) = dir();
        write(&web, "packages/old.json", r#"{"name":"Old"}"#);
        write(&web, "packages/both.json", r#"{"name":"From packages"}"#);
        write(&web, "layouts/both.json", r#"{"name":"From layouts"}"#);
        write(&web, "layouts/new.json", r#"{"name":"New"}"#);
        let layouts = web.layouts();
        let ids: Vec<&str> = layouts.iter().map(|info| info.id.as_str()).collect();
        assert_eq!(ids, ["both", "new", "old"]);
        assert_eq!(layouts[0].def.name, "From layouts", "layouts/ wins");
        assert!(!layouts[0].legacy);
        assert!(layouts[2].legacy);
        assert!(web.apply_layout("old", false).unwrap().applied);
        // Saving writes layouts/, never packages/.
        web.save_layout("old", br#"{"name":"Old, saved"}"#).unwrap();
        assert!(web.root().join("layouts/old.json").is_file());
        assert_eq!(web.load_layout("old").unwrap().name, "Old, saved");
        // Removing takes whichever files exist.
        web.remove_layout("both").unwrap();
        assert!(!web.root().join("layouts/both.json").exists());
        assert!(!web.root().join("packages/both.json").exists());
        assert!(web.remove_layout("both").is_err());
    }

    #[test]
    fn an_apply_whose_settings_would_be_too_large_changes_nothing() {
        // A layout just under the 64 KiB cap as a file, which settings.json
        // (the same widget options plus everything else) then exceeds: the
        // apply must fail before it installs anything.
        let (_temp, web) = dir();
        write(&web, "settings.json", r#"{"theme":"ember"}"#);
        let value = "x".repeat(48);
        let layout_with = |count: usize| {
            let options: Vec<String> = (0..count)
                .map(|i| format!("\"k{i:04}\":\"{value}\""))
                .collect();
            format!(
                r#"{{"mods":["clock"],"theme":"fjord","layout":{{"slots":{{"bar":[{{"widget":"clock/clock","options":{{{}}}}}]}}}}}}"#,
                options.join(",")
            )
        };
        let mut count = 1200;
        loop {
            if web
                .save_layout("big", layout_with(count).as_bytes())
                .is_err()
            {
                count -= 10;
                continue;
            }
            let size = fs::metadata(web.root().join("layouts/big.json"))
                .unwrap()
                .len();
            if size < MAX_JSON - 200 {
                assert!(size > MAX_JSON - 1200, "{size}");
                break;
            }
            count -= 1;
        }
        let before = fs::read(web.root().join("settings.json")).unwrap();
        let error = web.apply_layout("big", true).unwrap_err().to_string();
        assert!(error.contains("settings"), "{error}");
        assert!(
            !web.root().join("mods/clock").exists(),
            "no mod folder left"
        );
        assert!(!web.root().join("themes/fjord.json").exists());
        assert_eq!(fs::read(web.root().join("settings.json")).unwrap(), before);
    }

    #[test]
    fn switching_layouts_turns_off_only_what_the_last_one_turned_on() {
        let (_temp, web) = dir();
        for id in ["a", "b", "shared", "mine"] {
            write(&web, &format!("mods/{id}/mod.css"), "body{}");
        }
        // `mine` is on because the person turned it on.
        write(
            &web,
            "settings.json",
            r##"{"theme":"ember","accent":"#112233","disabledMods":["a","b","shared"]}"##,
        );
        web.save_layout(
            "one",
            br#"{"mods":["a","shared","mine"],"theme":"fjord","density":"compact"}"#,
        )
        .unwrap();
        web.save_layout(
            "two",
            br#"{"mods":["b","shared"],"theme":"paper","terminal":{"fontSize":15}}"#,
        )
        .unwrap();

        let one = web.apply_layout("one", false).unwrap().settings;
        assert_eq!(one.layout_mods, ["a", "shared"]);
        assert_eq!(one.disabled_mods, ["b"]);
        assert_eq!(one.accent, None, "the layout's theme brings its accent");
        assert_eq!(one.density, Density::Compact);

        let two = web.apply_layout("two", false).unwrap().settings;
        assert_eq!(two.layout_mods, ["b", "shared"]);
        assert_eq!(two.disabled_mods, ["a"], "a goes off, mine stays on");
        assert_eq!(two.layout_terminal.unwrap().font_size, Some(15));
        assert_eq!(two.density, Density::Comfortable, "back to the person's");

        let home = web.reset_layout().unwrap().settings;
        assert_eq!(home.active_layout, None);
        assert!(home.layout_mods.is_empty());
        assert_eq!(home.layout_terminal, None);
        assert_eq!(home.disabled_mods, ["a", "b", "shared"]);
        assert_eq!(home.theme, "ember");
        assert_eq!(home.accent.as_deref(), Some("#112233"));
        assert_eq!(home.layout, Layout::default());
        assert_eq!(home.background, Background::default());
        assert_eq!(home.layout_restore, None);
    }

    #[test]
    fn a_layout_with_unread_mods_is_applied_whole_or_not_at_all() {
        let (_temp, web) = dir();
        write(&web, "mods/third/mod.js", "x();");
        write(&web, "mods/third/SOURCE", "someone/repo\n");
        write(&web, "mods/mine/mod.js", "y();");
        write(
            &web,
            "settings.json",
            r#"{"disabledMods":["mine","third"]}"#,
        );
        web.save_layout("p", br#"{"mods":["mine","third"],"theme":"fjord"}"#)
            .unwrap();
        let before = fs::read_to_string(web.root().join("settings.json")).unwrap();
        let refused = web.apply_layout("p", false).unwrap();
        assert!(!refused.applied);
        assert_eq!(
            refused.review,
            vec![ReviewMod {
                id: "third".to_owned(),
                source: "someone/repo".to_owned()
            }]
        );
        assert_eq!(
            fs::read_to_string(web.root().join("settings.json")).unwrap(),
            before,
            "nothing was changed, not even the mod written here"
        );
        let applied = web.apply_layout("p", true).unwrap();
        assert!(applied.applied);
        assert!(applied.settings.disabled_mods.is_empty());
        assert_eq!(applied.settings.layout_mods, ["mine", "third"]);
        assert_eq!(applied.settings.theme, "fjord");
        assert!(applied.reload);
    }
}
