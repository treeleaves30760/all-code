//! What alc ships: official mods, layouts and themes, and the templates a
//! new mod starts from.

use std::fs;
use std::path::PathBuf;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::config::atomic_write;

use super::layouts::LayoutDef;
use super::mods::{Manifest, OFFICIAL_SOURCE};
use super::names::{is_slug, truncate};
use super::themes::ThemeFile;
use super::{CUSTOM_FILES, WebDir};

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct Catalog {
    pub mods: Vec<CatalogEntry>,
    pub layouts: Vec<CatalogEntry>,
    pub themes: Vec<CatalogEntry>,
    pub templates: Vec<CatalogEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Whether something with this id is in the folder already.
    pub installed: bool,
    /// For a layout: the whole file, so the page can draw its thumbnail
    /// before it is installed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<LayoutDef>,
}

/// Which kind of catalog entry to install.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum CatalogKind {
    Mod,
    #[serde(alias = "package")]
    Layout,
    Theme,
}

impl WebDir {
    /// The official mods, layouts and themes alc ships, and the templates
    /// a new mod starts from.
    pub(crate) fn catalog(&self) -> Catalog {
        let mut catalog = Catalog::default();
        for (path, text) in CUSTOM_FILES {
            let parts: Vec<&str> = path.split('/').collect();
            match parts.as_slice() {
                ["examples", "mods", id, "mod.json"] => {
                    let manifest: Manifest = serde_json::from_str(text).unwrap_or_default();
                    catalog.mods.push(CatalogEntry {
                        id: (*id).to_owned(),
                        name: manifest.name.unwrap_or_else(|| (*id).to_owned()),
                        description: manifest.description.unwrap_or_default(),
                        installed: self.root.join("mods").join(id).is_dir(),
                        layout: None,
                    });
                }
                ["examples", "templates", id, "mod.json"] => {
                    let manifest: Manifest = serde_json::from_str(text).unwrap_or_default();
                    catalog.templates.push(CatalogEntry {
                        id: (*id).to_owned(),
                        name: manifest.name.unwrap_or_else(|| (*id).to_owned()),
                        description: manifest.description.unwrap_or_default(),
                        installed: false,
                        layout: None,
                    });
                }
                ["examples", "layouts", file] => {
                    if let Some(id) = file.strip_suffix(".json") {
                        let def: LayoutDef = serde_json::from_str(text).unwrap_or_default();
                        let def = def.clamp(id);
                        catalog.layouts.push(CatalogEntry {
                            id: id.to_owned(),
                            name: def.name.clone(),
                            description: def.description.clone(),
                            installed: self.layout_path(id).is_some(),
                            layout: Some(def),
                        });
                    }
                }
                ["examples", "themes", file] => {
                    if let Some(id) = file.strip_suffix(".json") {
                        let theme: ThemeFile = serde_json::from_str(text).unwrap_or_default();
                        catalog.themes.push(CatalogEntry {
                            id: id.to_owned(),
                            name: theme.name.unwrap_or_else(|| id.to_owned()),
                            description: String::new(),
                            installed: self
                                .root
                                .join("themes")
                                .join(format!("{id}.json"))
                                .is_file(),
                            layout: None,
                        });
                    }
                }
                _ => {}
            }
        }
        catalog
    }

    pub(super) fn catalog_has(&self, kind: CatalogKind, id: &str) -> bool {
        let catalog = self.catalog();
        let list = match kind {
            CatalogKind::Mod => &catalog.mods,
            CatalogKind::Layout => &catalog.layouts,
            CatalogKind::Theme => &catalog.themes,
        };
        list.iter().any(|entry| entry.id == id)
    }

    /// Copies an official mod, layout or theme into the folder. A mod
    /// arrives on - it is alc's own code, the same trust as the page - and
    /// replaces an installed copy only with `force`.
    pub(crate) fn install_official(&self, kind: CatalogKind, id: &str, force: bool) -> Result<()> {
        let _lock = self.settings_lock()?;
        self.copy_official(kind, id, force)?;
        if matches!(kind, CatalogKind::Mod) {
            let (settings, error) = self.load_settings();
            if error.is_none() && settings.disabled_mods.iter().any(|off| off == id) {
                self.save_switches(&[id.to_owned()], true)?;
            }
        }
        Ok(())
    }

    /// A layout already holds the settings lock and writes its own switches.
    pub(super) fn copy_official(&self, kind: CatalogKind, id: &str, force: bool) -> Result<()> {
        if !is_slug(id) {
            bail!("`{id}` is not an id");
        }
        let (prefix, target): (String, PathBuf) = match kind {
            CatalogKind::Mod => (
                format!("examples/mods/{id}/"),
                self.root.join("mods").join(id),
            ),
            CatalogKind::Layout => (
                format!("examples/layouts/{id}.json"),
                self.root.join("layouts").join(format!("{id}.json")),
            ),
            CatalogKind::Theme => (
                format!("examples/themes/{id}.json"),
                self.root.join("themes").join(format!("{id}.json")),
            ),
        };
        let files: Vec<&(&str, &str)> = CUSTOM_FILES
            .iter()
            .filter(|(path, _)| path.starts_with(&prefix) || *path == prefix)
            .collect();
        if files.is_empty() {
            bail!("alc ships no {kind:?} named `{id}`", kind = kind);
        }
        if target.exists() && !force {
            bail!("{} already exists", target.display());
        }
        match kind {
            CatalogKind::Mod => {
                if target.exists() {
                    fs::remove_dir_all(&target)?;
                }
                fs::create_dir_all(&target)?;
                for (path, text) in files {
                    let name = &path[prefix.len()..];
                    atomic_write(&target.join(name), text.as_bytes(), false)?;
                }
                fs::write(target.join("SOURCE"), format!("{OFFICIAL_SOURCE}\n"))?;
            }
            CatalogKind::Layout | CatalogKind::Theme => {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                atomic_write(&target, files[0].1.as_bytes(), false)?;
            }
        }
        Ok(())
    }

    /// Starts a mod from one of the templates, with its id and name filled
    /// in. The mod arrives on: a person made it on purpose.
    pub(crate) fn create_mod(&self, id: &str, template: &str, name: Option<&str>) -> Result<()> {
        let _lock = self.settings_lock()?;
        if !is_slug(id) {
            bail!("`{id}` is not a mod id ([a-z0-9_-], up to 48)");
        }
        if !is_slug(template) {
            bail!("`{template}` is not a template");
        }
        let dir = self.root.join("mods").join(id);
        if dir.exists() {
            bail!("mods/{id} already exists");
        }
        let prefix = format!("examples/templates/{template}/");
        let files: Vec<&(&str, &str)> = CUSTOM_FILES
            .iter()
            .filter(|(path, _)| path.starts_with(&prefix))
            .collect();
        if files.is_empty() {
            bail!("there is no template `{template}`");
        }
        let name = name
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| truncate(name, 60))
            .unwrap_or_else(|| id.to_owned());
        // Quoted so a name cannot break out of the JSON or JS string it is
        // put in; the quotes themselves come off.
        let quoted = serde_json::to_string(&name)?;
        let bare = &quoted[1..quoted.len() - 1];
        fs::create_dir_all(&dir)?;
        for (path, text) in files {
            let file = &path[prefix.len()..];
            let text = text.replace("__MOD_ID__", id).replace("__MOD_NAME__", bare);
            atomic_write(&dir.join(file), text.as_bytes(), false)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::web::test_support::{dir, write};

    #[test]
    fn the_catalog_lists_official_mods_layouts_and_templates() {
        let (_temp, web) = dir();
        let catalog = web.catalog();
        for id in ["clock", "quick-prompts", "ambient", "session-overview"] {
            assert!(catalog.mods.iter().any(|entry| entry.id == id), "{id}");
        }
        assert!(catalog.layouts.iter().any(|entry| entry.id == "cockpit"));
        assert!(catalog.templates.iter().any(|entry| entry.id == "widget"));
        assert!(catalog.mods.iter().all(|entry| !entry.installed));
        // Every official layout names only official mods, so applying one
        // never leaves a hole.
        for layout in &catalog.layouts {
            let text = CUSTOM_FILES
                .iter()
                .find(|(path, _)| *path == format!("examples/layouts/{}.json", layout.id))
                .unwrap()
                .1;
            let parsed: LayoutDef = serde_json::from_str(text).unwrap();
            for id in &parsed.mods {
                assert!(
                    catalog.mods.iter().any(|entry| &entry.id == id),
                    "{} needs {id}",
                    layout.id
                );
            }
        }
    }

    #[test]
    fn installing_an_official_mod_turns_it_on_and_applying_a_layout_installs_its_mods() {
        let (_temp, web) = dir();
        write(&web, "settings.json", r#"{"disabledMods":["clock"]}"#);
        web.install_official(CatalogKind::Mod, "clock", false)
            .unwrap();
        assert!(web.root().join("mods/clock/mod.js").is_file());
        assert!(
            !web.load_settings()
                .0
                .disabled_mods
                .contains(&"clock".to_owned())
        );
        assert!(
            web.install_official(CatalogKind::Mod, "clock", false)
                .is_err()
        );
        assert!(
            web.install_official(CatalogKind::Mod, "nope", false)
                .is_err()
        );

        web.install_official(CatalogKind::Layout, "cockpit", false)
            .unwrap();
        assert!(web.root().join("layouts/cockpit.json").is_file());
        let applied = web.apply_layout("cockpit", false).unwrap();
        assert!(applied.applied);
        assert!(applied.missing.is_empty(), "{:?}", applied.missing);
        assert!(applied.installed.contains(&"session-overview".to_owned()));
        assert!(applied.reload);
        let (settings, _) = web.load_settings();
        assert_eq!(settings.active_layout.as_deref(), Some("cockpit"));
        assert!(settings.layout.slots.contains_key("list.top"));
        assert!(settings.layout.explicit);
        assert!(web.root().join("mods/session-overview/mod.js").is_file());
        // clock was on before (the person's own), so it is not the layout's.
        assert!(!settings.layout_mods.contains(&"clock".to_owned()));
        assert!(
            settings
                .layout_mods
                .contains(&"session-overview".to_owned())
        );
    }

    #[test]
    fn a_new_mod_comes_from_a_template_with_its_id_filled_in() {
        let (_temp, web) = dir();
        web.create_mod("my-thing", "widget", Some("My \"thing\""))
            .unwrap();
        let script = fs::read_to_string(web.root().join("mods/my-thing/mod.js")).unwrap();
        assert!(script.contains("alc.define('my-thing'"));
        assert!(!script.contains("__MOD_ID__"));
        let manifest: Manifest = serde_json::from_str(
            &fs::read_to_string(web.root().join("mods/my-thing/mod.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest.name.as_deref(), Some("My \"thing\""));
        assert!(web.create_mod("my-thing", "widget", None).is_err());
        assert!(web.create_mod("other", "no-such", None).is_err());
        assert!(web.create_mod("../x", "widget", None).is_err());
        assert!(web.check().is_empty(), "{:?}", web.check());
    }
}
