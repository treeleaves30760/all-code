//! Mods in `mods/`: listing them, reading their files, switching them on
//! and off, and where they came from.

use std::fs;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::csp::csp_hash;
use super::disk::{is_plain_file, read_capped, slugs};
use super::names::{is_slug, truncate};
use super::settings::WebSettings;
use super::{MAX_JSON, WebDir};

/// The largest mod file served. A mod is a page feature, not a framework.
const MAX_MOD_FILE: u64 = 256 * 1024;

/// One mod as the page lists it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: Option<String>,
    pub author: Option<String>,
    pub enabled: bool,
    pub has_js: bool,
    pub has_css: bool,
    /// The CSP hash of `mod.js`, so the page can tell which scripts changed
    /// on disk since it loaded them.
    pub script_hash: Option<String>,
    /// What is wrong with it, in a sentence; a broken mod is listed, not
    /// hidden, so the settings page can say why it did not load.
    pub error: Option<String>,
    /// Where it was installed from (`SOURCE`), so switching on one from
    /// elsewhere can say so; none for a mod written here. A viewer gets
    /// the short form only (see `snapshot`).
    pub source: Option<String>,
    /// Installed by alc itself (`SOURCE` is `alc (official)`), which is
    /// what earns the Official badge - never the id alone.
    pub official: bool,
}

/// Which of a mod's two loadable files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModFile {
    Script,
    Style,
}

impl ModFile {
    fn name(self) -> &'static str {
        match self {
            Self::Script => "mod.js",
            Self::Style => "mod.css",
        }
    }
}

impl WebDir {
    /// Whether `mods/<id>` is an installed mod folder.
    pub(crate) fn has_mod(&self, id: &str) -> bool {
        is_slug(id)
            && fs::symlink_metadata(self.root.join("mods").join(id))
                .is_ok_and(|meta| meta.file_type().is_dir())
    }

    /// Turns an installed mod on or off in settings.json. A mod switched by
    /// hand is the person's from then on: the next layout switch or Default
    /// leaves it as they set it.
    pub(crate) fn set_enabled(&self, id: &str, on: bool) -> Result<()> {
        let _lock = self.settings_lock()?;
        if !is_slug(id) {
            bail!("`{id}` is not a mod id");
        }
        if !self.has_mod(id) {
            bail!("there is no mods/{id}");
        }
        self.save_switches(&[id.to_owned()], on)
    }

    /// Caller holds the settings lock. An installer can switch off a whole
    /// bundle before any of its folders become visible.
    pub(in crate::remote) fn save_switches(&self, ids: &[String], on: bool) -> Result<()> {
        let (mut settings, error) = self.load_settings();
        if let Some(error) = error {
            bail!("{error}; fix settings.json first (alc remote web check)");
        }
        settings.layout_mods.retain(|mine| !ids.contains(mine));
        settings.disabled_mods.retain(|off| !ids.contains(off));
        if !on {
            settings.disabled_mods.extend_from_slice(ids);
        }
        self.write_settings(&settings.clamp())
    }

    /// Deletes a mod's folder and forgets its switch and its saved state.
    pub(crate) fn remove_mod(&self, id: &str) -> Result<()> {
        let _lock = self.settings_lock()?;
        if !is_slug(id) {
            bail!("`{id}` is not a mod id");
        }
        let dir = self.root.join("mods").join(id);
        let is_real_dir = fs::symlink_metadata(&dir)
            .map(|meta| meta.file_type().is_dir())
            .unwrap_or(false);
        if !is_real_dir {
            bail!("there is no mods/{id}");
        }
        fs::remove_dir_all(&dir).with_context(|| format!("could not remove mods/{id}"))?;
        let (mut settings, error) = self.load_settings();
        if error.is_none() {
            settings.disabled_mods.retain(|off| off != id);
            settings.mod_settings.remove(id);
            self.write_settings(&settings)?;
        }
        Ok(())
    }

    /// Every mod folder, enabled or not, sorted by id.
    pub(crate) fn mods(&self, settings: &WebSettings) -> Vec<ModInfo> {
        let mut mods = Vec::new();
        for id in slugs(&self.root.join("mods"), true) {
            let dir = self.root.join("mods").join(&id);
            let mut info = ModInfo {
                name: id.clone(),
                enabled: !settings.disabled_mods.contains(&id),
                id,
                description: String::new(),
                version: None,
                author: None,
                has_js: is_plain_file(&dir.join("mod.js")),
                has_css: is_plain_file(&dir.join("mod.css")),
                script_hash: None,
                error: None,
                source: None,
                official: false,
            };
            info.source = Some(self.mod_source(&info.id)).filter(|source| !source.is_empty());
            info.official = info.source.as_deref() == Some(OFFICIAL_SOURCE);
            match read_capped(&dir.join("mod.json"), MAX_JSON) {
                Ok(Some(text)) => match serde_json::from_str::<Manifest>(&text) {
                    Ok(manifest) => {
                        if let Some(name) = manifest.name.filter(|name| !name.trim().is_empty()) {
                            info.name = truncate(name.trim(), 60);
                        }
                        info.description =
                            truncate(manifest.description.unwrap_or_default().trim(), 280);
                        info.version = manifest.version.map(|value| truncate(&value, 24));
                        info.author = manifest.author.map(|value| truncate(&value, 60));
                    }
                    Err(error) => info.error = Some(format!("mod.json: {error}")),
                },
                Ok(None) => {}
                Err(error) => info.error = Some(error.to_string()),
            }
            if !info.has_js && !info.has_css && info.error.is_none() {
                info.error = Some("has neither mod.js nor mod.css".to_owned());
            }
            for (present, file) in [
                (info.has_js, ModFile::Script),
                (info.has_css, ModFile::Style),
            ] {
                if !present || info.error.is_some() {
                    continue;
                }
                match self.mod_file(&info.id, file) {
                    Ok(text) if file == ModFile::Script => info.script_hash = Some(csp_hash(&text)),
                    Ok(_) => {}
                    Err(error) => info.error = Some(error.to_string()),
                }
            }
            mods.push(info);
        }
        mods
    }

    /// One mod file's text. Refuses anything but the fixed names, a symlink,
    /// an oversized file, or bytes that are not UTF-8 - the page hashes the
    /// text it is given, so it has to be exactly the text on disk.
    pub(crate) fn mod_file(&self, id: &str, file: ModFile) -> Result<String> {
        if !is_slug(id) {
            bail!("not a mod id");
        }
        let dir = self.root.join("mods").join(id);
        let is_real_dir = fs::symlink_metadata(&dir)
            .map(|meta| meta.file_type().is_dir())
            .unwrap_or(false);
        if !is_real_dir {
            bail!("no such mod");
        }
        let path = dir.join(file.name());
        match read_capped(&path, MAX_MOD_FILE)? {
            // A browser's UTF-8 decoder drops a leading byte-order mark, so
            // the page would hash different text than this one did.
            Some(text) => Ok(text
                .strip_prefix('\u{feff}')
                .map(str::to_owned)
                .unwrap_or(text)),
            None => bail!("{} is missing", file.name()),
        }
    }

    /// The CSP source for every enabled mod's script, so the page may run
    /// exactly those bytes and nothing else inline.
    pub(crate) fn script_hashes(&self) -> Vec<String> {
        // Fail closed: with settings.json unreadable, which mods are off is
        // unknown, and running one the operator turned off is the worse
        // mistake.
        let (settings, error) = self.load_settings();
        if error.is_some() {
            return Vec::new();
        }
        self.mods(&settings)
            .into_iter()
            .filter(|info| info.enabled && info.error.is_none())
            .filter_map(|info| info.script_hash)
            .collect()
    }

    /// Where a mod was installed from, as its `SOURCE` file says.
    pub(super) fn mod_source(&self, id: &str) -> String {
        read_capped(&self.root.join("mods").join(id).join("SOURCE"), 4096)
            .ok()
            .flatten()
            .map(|text| truncate(text.trim(), 200))
            .unwrap_or_default()
    }

    /// A mod alc shipped, or one written here (no SOURCE file): nothing a
    /// person has not had the chance to read before it runs.
    pub(super) fn is_trusted_mod(&self, id: &str) -> bool {
        match read_capped(&self.root.join("mods").join(id).join("SOURCE"), 4096) {
            Ok(Some(source)) => source.trim() == OFFICIAL_SOURCE,
            Ok(None) => true,
            Err(_) => false,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Manifest {
    pub(super) name: Option<String>,
    pub(super) description: Option<String>,
    version: Option<String>,
    author: Option<String>,
}

/// What alc writes to `mods/<id>/SOURCE` for a mod it installs itself.
pub(super) const OFFICIAL_SOURCE: &str = "alc (official)";

/// A source short enough for anyone to see: a GitHub source as it is, a
/// local folder by its last name only (the path names the hub's user).
pub(super) fn short_source(source: &str) -> String {
    let text = source.trim();
    let absolute = text.starts_with('/')
        || text.starts_with("~/")
        || text.starts_with("\\\\")
        || (text.len() > 2
            && text.as_bytes()[1] == b':'
            && matches!(text.as_bytes()[2], b'\\' | b'/'));
    if !absolute {
        return text.to_owned();
    }
    match text.split(['/', '\\']).rfind(|part| !part.is_empty()) {
        Some(last) => format!("…/{last}"),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::web::catalog::CatalogKind;
    use crate::remote::web::test_support::{dir, write};

    #[test]
    fn mods_are_listed_with_manifest_and_state() {
        let (_temp, web) = dir();
        write(
            &web,
            "mods/alpha/mod.json",
            r#"{"name":"Alpha","description":"first"}"#,
        );
        write(&web, "mods/alpha/mod.js", "alc.toast('hi');");
        write(&web, "mods/beta/mod.css", "body{}");
        write(&web, "mods/empty/README", "x");
        write(&web, "settings.json", r#"{"disabledMods":["beta"]}"#);
        let (settings, _) = web.load_settings();
        let mods = web.mods(&settings);
        assert_eq!(mods.len(), 3);
        assert_eq!(mods[0].name, "Alpha");
        assert!(mods[0].enabled && mods[0].has_js && !mods[0].has_css);
        assert!(!mods[1].enabled && mods[1].has_css);
        assert!(mods[2].error.as_deref().unwrap().contains("neither"));
        assert_eq!(web.script_hashes(), vec![csp_hash("alc.toast('hi');")]);
    }

    #[test]
    fn mod_files_refuse_bad_ids_and_symlinks() {
        let (temp, web) = dir();
        assert!(web.mod_file("../x", ModFile::Script).is_err());
        assert!(web.mod_file("nope", ModFile::Script).is_err());
        #[cfg(unix)]
        {
            let secret = temp.path().join("secret.txt");
            fs::write(&secret, "token").unwrap();
            fs::create_dir_all(web.root().join("mods/sneaky")).unwrap();
            std::os::unix::fs::symlink(&secret, web.root().join("mods/sneaky/mod.js")).unwrap();
            assert!(web.mod_file("sneaky", ModFile::Script).is_err());
            assert!(web.script_hashes().is_empty());
        }
        let _ = temp;
    }

    #[test]
    fn a_mod_switched_by_hand_is_the_persons() {
        let (_temp, web) = dir();
        for id in ["a", "b"] {
            write(&web, &format!("mods/{id}/mod.css"), "body{}");
        }
        write(&web, "settings.json", r#"{"disabledMods":["a","b"]}"#);
        web.save_layout("one", br#"{"mods":["a"]}"#).unwrap();
        web.save_layout("two", br#"{"mods":["b"]}"#).unwrap();
        assert_eq!(
            web.apply_layout("one", false).unwrap().settings.layout_mods,
            ["a"]
        );
        // Switched off and on again by hand: now the person's choice.
        web.set_enabled("a", false).unwrap();
        web.set_enabled("a", true).unwrap();
        assert!(web.load_settings().0.layout_mods.is_empty());
        let two = web.apply_layout("two", false).unwrap().settings;
        assert!(!two.disabled_mods.contains(&"a".to_owned()), "a stays on");
        assert_eq!(two.layout_mods, ["b"]);
    }

    #[test]
    fn only_an_installed_mod_can_be_switched() {
        let (_temp, web) = dir();
        assert!(web.set_enabled("ghost", true).is_err());
        assert!(web.set_enabled("ghost", false).is_err());
        assert!(!web.root().join("settings.json").exists());
    }

    #[test]
    fn an_unreadable_source_cannot_skip_a_layouts_review() {
        let (_temp, web) = dir();
        write(&web, "mods/clock/mod.css", "body{}");
        fs::create_dir(web.root().join("mods/clock/SOURCE")).unwrap();
        assert!(!web.is_trusted_mod("clock"));
    }

    #[test]
    fn official_is_what_alc_wrote_not_the_id() {
        let (_temp, web) = dir();
        // A repo shipping alc's ids: not official.
        write(&web, "mods/clock/mod.css", "body{}");
        write(&web, "mods/clock/SOURCE", "someone/repo\n");
        write(
            &web,
            "layouts/cockpit.json",
            r#"{"name":"Cockpit","mods":[]}"#,
        );
        let mods = web.mods(&WebSettings::default());
        assert!(!mods[0].official);
        assert!(!web.layouts()[0].official);
        // What alc installs itself: official.
        web.install_official(CatalogKind::Mod, "clock", true)
            .unwrap();
        web.install_official(CatalogKind::Layout, "cockpit", true)
            .unwrap();
        assert!(web.mods(&WebSettings::default())[0].official);
        assert!(web.layouts()[0].official);
    }
}
