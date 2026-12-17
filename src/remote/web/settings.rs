//! `settings.json`: the typed settings, how each field is clamped, and
//! loading and saving them.

use std::collections::BTreeMap;
use std::fs;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::atomic_write;

use super::backgrounds::is_image_name;
use super::disk::read_capped;
use super::names::{is_font_family, is_hex_colour, is_slug, is_theme_name, is_widget_key};
use super::{MAX_JSON, WebDir};

/// The slots a widget can be placed in. `float` is a window of its own.
pub(crate) const SLOTS: [&str; 9] = [
    "bar",
    "list.top",
    "list.bottom",
    "card",
    "view.top",
    "view.bottom",
    "view.left",
    "view.right",
    "float",
];

/// Panels whose width a person can drag, and the range each is held to.
const PANEL_SIZES: [(&str, u32, u32); 4] = [
    ("rail", 220, 640),
    ("files", 260, 1200),
    ("left", 180, 900),
    ("right", 180, 900),
];

/// Built-in backgrounds the page draws with CSS alone.
pub(crate) const BACKGROUND_PRESETS: [&str; 8] = [
    "aurora",
    "dusk",
    "mesh",
    "grid",
    "dots",
    "blueprint",
    "sunrise",
    "forest",
];

/// How many widgets one slot holds.
const MAX_PER_SLOT: usize = 24;

/// The page's settings, as `settings.json` holds them.
///
/// Typed rather than passed through: what the browser sends is parsed into
/// this, clamped, and only then written, so a hand-edit and a page save end
/// up in the same shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct WebSettings {
    /// `system`, `light`, `dark`, a built-in theme id, or a file in
    /// `themes/`.
    pub theme: String,
    /// `#rrggbb`, or none for the theme's own.
    pub accent: Option<String>,
    pub density: Density,
    pub terminal: TerminalSettings,
    /// Mods present on disk but not loaded.
    pub disabled_mods: Vec<String>,
    /// Each mod's own saved state, keyed by mod id. Opaque to alc.
    pub mod_settings: Map<String, Value>,
    /// Where each mod widget is drawn, and how wide the panels are.
    pub layout: Layout,
    pub background: Background,
    /// The layout last applied, if any. The page writes it to
    /// `body[data-layout]`, which is what a layout's skin CSS is scoped to.
    /// Read from the 2.8 `package` key too.
    #[serde(alias = "package")]
    pub active_layout: Option<String>,
    /// Mods the active layout switched on that were off before it, so the
    /// next layout (or Default) can switch exactly those off again. A mod
    /// the person had on themselves is never listed, so never turned off.
    pub layout_mods: Vec<String>,
    /// The active layout's terminal settings, laid over `terminal`. Kept
    /// apart so leaving the layout gives the person their own back.
    pub layout_terminal: Option<TerminalOverride>,
    /// The person's own theme, accent and density from before a layout
    /// took them over; Default puts them back.
    pub layout_restore: Option<LookRestore>,
}

/// What a layout may set about the terminal: a subset of
/// [`TerminalSettings`], each field optional, clamped the same way.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct TerminalOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_size: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_height: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor_style: Option<CursorStyle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor_blink: Option<bool>,
}

impl TerminalOverride {
    /// Clamped like the person's own settings; `None` when nothing is left.
    pub(super) fn clamp(mut self) -> Option<Self> {
        self.font_size = self.font_size.map(|size| size.clamp(8, 28));
        self.font_family = self
            .font_family
            .take()
            .map(|family| family.trim().to_owned())
            .filter(|family| !family.is_empty() && is_font_family(family));
        self.line_height = self
            .line_height
            .filter(|height| height.is_finite())
            .map(|height| height.clamp(1.0, 2.0));
        (self != Self::default()).then_some(self)
    }
}

/// The look a person had before a layout replaced it. Every field has a
/// default, so a hand-edited half of one cannot stop settings.json parsing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct LookRestore {
    pub theme: String,
    pub accent: Option<String>,
    pub density: Density,
}

impl Default for LookRestore {
    fn default() -> Self {
        Self {
            theme: "system".to_owned(),
            accent: None,
            density: Density::Comfortable,
        }
    }
}

/// Where widgets go. A widget no slot names and `hidden` does not list is
/// drawn in the slot its mod suggests, so turning a mod on shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Layout {
    /// Slot name -> the widgets in it, in order.
    #[serde(deserialize_with = "lenient_slots")]
    pub slots: BTreeMap<String, Vec<Placement>>,
    /// Widgets (`mod/widget`) taken out of every slot.
    #[serde(deserialize_with = "lenient_strings")]
    pub hidden: Vec<String>,
    /// Panel widths in CSS pixels: `rail`, `files`, `left`, `right`.
    pub sizes: BTreeMap<String, u32>,
    /// Which side of the terminal the file panel sits on.
    pub files_side: Side,
    /// The session list on the other side of the terminal.
    pub rail_side: Side,
    /// Only what `slots` names is drawn: a widget its mod suggests a slot
    /// for stays out until placed. Set by a layout, so applying one gives
    /// exactly its page rather than its page plus whatever was on before.
    pub explicit: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Placement {
    /// `mod/widget`.
    pub widget: String,
    /// The widget's own options, as its mod declared them. Opaque to alc.
    #[serde(default)]
    pub options: Map<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Side {
    Left,
    Right,
}

/// What is drawn behind the page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Background {
    pub kind: BackgroundKind,
    /// A preset name, an image in `backgrounds/`, or a mod's `mod/id`.
    pub value: String,
    /// How much the page's own colour covers it, 0-95 percent.
    pub dim: u32,
    /// Blur, 0-40 px.
    pub blur: u32,
    /// The terminal's opacity over it, 30-100 percent.
    pub terminal: u32,
}

impl Default for Background {
    fn default() -> Self {
        Self {
            kind: BackgroundKind::None,
            value: String::new(),
            dim: 35,
            blur: 0,
            terminal: 100,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum BackgroundKind {
    #[default]
    None,
    Preset,
    Image,
    Mod,
}

impl Background {
    pub(super) fn clamp(mut self) -> Self {
        self.dim = self.dim.min(95);
        self.blur = self.blur.min(40);
        self.terminal = self.terminal.clamp(30, 100);
        let valid = match self.kind {
            BackgroundKind::None => true,
            BackgroundKind::Preset => BACKGROUND_PRESETS.contains(&self.value.as_str()),
            BackgroundKind::Image => is_image_name(&self.value),
            BackgroundKind::Mod => is_widget_key(&self.value),
        };
        if !valid || self.kind == BackgroundKind::None {
            self.kind = BackgroundKind::None;
            self.value.clear();
        }
        self
    }
}

/// Slots as the page and a hand edit write them, keeping every entry that
/// is a placement and dropping the rest, so one bad entry in a layout or a
/// hand-edited settings.json costs that entry rather than the whole file.
fn lenient_slots<'de, D>(deserializer: D) -> Result<BTreeMap<String, Vec<Placement>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Value::deserialize(deserializer)?;
    let mut slots = BTreeMap::new();
    if let Value::Object(map) = raw {
        for (slot, list) in map {
            let Value::Array(entries) = list else {
                continue;
            };
            let placements: Vec<Placement> = entries
                .into_iter()
                .filter_map(|entry| {
                    let widget = entry.get("widget")?.as_str()?.to_owned();
                    let options = match entry.get("options") {
                        Some(Value::Object(options)) => options.clone(),
                        _ => Map::new(),
                    };
                    Some(Placement { widget, options })
                })
                .collect();
            slots.insert(slot, placements);
        }
    }
    Ok(slots)
}

/// A list of strings, keeping the strings and dropping anything else.
fn lenient_strings<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Value::deserialize(deserializer)?;
    Ok(match raw {
        Value::Array(entries) => entries
            .into_iter()
            .filter_map(|entry| entry.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    })
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            slots: BTreeMap::new(),
            hidden: Vec::new(),
            sizes: BTreeMap::new(),
            files_side: Side::Right,
            rail_side: Side::Left,
            explicit: false,
        }
    }
}

impl Layout {
    pub(super) fn clamp(mut self) -> Self {
        self.slots.retain(|slot, _| SLOTS.contains(&slot.as_str()));
        for placements in self.slots.values_mut() {
            placements.retain(|placement| is_widget_key(&placement.widget));
            placements.truncate(MAX_PER_SLOT);
        }
        self.slots.retain(|_, placements| !placements.is_empty());
        self.hidden.retain(|key| is_widget_key(key));
        self.hidden.sort();
        self.hidden.dedup();
        self.sizes = self
            .sizes
            .into_iter()
            .filter_map(|(key, value)| {
                PANEL_SIZES
                    .iter()
                    .find(|(name, _, _)| *name == key)
                    .map(|(_, min, max)| (key, value.clamp(*min, *max)))
            })
            .collect();
        self
    }
}

impl Default for WebSettings {
    fn default() -> Self {
        Self {
            theme: "system".to_owned(),
            accent: None,
            density: Density::Comfortable,
            terminal: TerminalSettings::default(),
            disabled_mods: Vec::new(),
            mod_settings: Map::new(),
            layout: Layout::default(),
            background: Background::default(),
            active_layout: None,
            layout_mods: Vec::new(),
            layout_terminal: None,
            layout_restore: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Density {
    Comfortable,
    Compact,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct TerminalSettings {
    /// None lets the page pick for the screen it is on.
    pub font_size: Option<u16>,
    pub font_family: Option<String>,
    pub line_height: f32,
    pub cursor_style: CursorStyle,
    pub cursor_blink: bool,
    pub scrollback: u32,
    /// Plain sessions are fitted to the page that opens them, the way a
    /// `--mux` one is by default, until a terminal on them is resized.
    pub fit_plain: bool,
}

impl Default for TerminalSettings {
    fn default() -> Self {
        Self {
            font_size: None,
            font_family: None,
            line_height: 1.0,
            cursor_style: CursorStyle::Block,
            cursor_blink: true,
            scrollback: 5_000,
            fit_plain: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum CursorStyle {
    Block,
    Bar,
    Underline,
}

impl WebSettings {
    /// Brings every field into the range the page can draw.
    pub(super) fn clamp(mut self) -> Self {
        if !is_theme_name(&self.theme) {
            self.theme = "system".to_owned();
        }
        if let Some(accent) = &self.accent
            && !is_hex_colour(accent)
        {
            self.accent = None;
        }
        let terminal = &mut self.terminal;
        terminal.font_size = terminal.font_size.map(|size| size.clamp(8, 28));
        terminal.font_family = terminal
            .font_family
            .take()
            .map(|family| family.trim().to_owned())
            .filter(|family| !family.is_empty() && is_font_family(family));
        terminal.line_height = if terminal.line_height.is_finite() {
            terminal.line_height.clamp(1.0, 2.0)
        } else {
            1.0
        };
        terminal.scrollback = terminal.scrollback.clamp(500, 100_000);
        self.disabled_mods.retain(|id| is_slug(id));
        self.disabled_mods.sort();
        self.disabled_mods.dedup();
        self.mod_settings.retain(|id, _| is_slug(id));
        self.layout = self.layout.clamp();
        self.background = self.background.clamp();
        self.active_layout = self.active_layout.filter(|id| is_slug(id));
        self.layout_mods.retain(|id| is_slug(id));
        self.layout_mods.sort();
        self.layout_mods.dedup();
        self.layout_terminal = self.layout_terminal.and_then(TerminalOverride::clamp);
        if let Some(restore) = &mut self.layout_restore {
            if !is_theme_name(&restore.theme) {
                restore.theme = "system".to_owned();
            }
            restore.accent = restore.accent.take().filter(|accent| is_hex_colour(accent));
        }
        self
    }
}

impl WebDir {
    pub(crate) fn load_settings(&self) -> (WebSettings, Option<String>) {
        let path = self.root.join("settings.json");
        match read_capped(&path, MAX_JSON) {
            Ok(None) => (WebSettings::default(), None),
            Ok(Some(text)) => match serde_json::from_str::<WebSettings>(&text) {
                Ok(settings) => (settings.clamp(), None),
                Err(error) => (
                    WebSettings::default(),
                    Some(format!("settings.json: {error}")),
                ),
            },
            Err(error) => (WebSettings::default(), Some(error.to_string())),
        }
    }

    /// Parses, clamps and writes what the page sent; answers with what was
    /// actually saved.
    pub(crate) fn save_settings(&self, body: &[u8]) -> Result<WebSettings> {
        if body.len() as u64 > MAX_JSON {
            bail!("settings are larger than 64 KiB");
        }
        // A file that does not parse is somebody's hand edit, and the page
        // is holding defaults in its place: saving them would erase it.
        let _lock = self.settings_lock()?;
        let (current, error) = self.load_settings();
        if let Some(error) = error {
            bail!("{error}; fix it (alc remote web check) before saving from the page");
        }
        let mut settings: WebSettings =
            serde_json::from_slice(body).context("settings are not valid JSON")?;
        // Which mods run and which layout is on are the server's to change,
        // through their own routes: a page saving from a copy taken before
        // an install, an apply or a Default would otherwise undo it - and a
        // mod "arrives off" only by being listed here.
        settings.disabled_mods = current.disabled_mods;
        settings.active_layout = current.active_layout;
        settings.layout_mods = current.layout_mods;
        settings.layout_terminal = current.layout_terminal;
        settings.layout_restore = current.layout_restore;
        let settings = settings.clamp();
        // Measured after indentation (see write_settings): a body under the
        // cap can pretty-print past it.
        self.write_settings(&settings)?;
        Ok(settings)
    }

    /// Serialize read-modify-write across the CLI and every running hub.
    /// A stale page save must not lose the disabled list from an install.
    pub(in crate::remote) fn settings_lock(&self) -> Result<crate::file_lock::FileLock> {
        crate::file_lock::FileLock::acquire(&self.root.join(".settings.lock"))
    }

    pub(super) fn write_settings(&self, settings: &WebSettings) -> Result<()> {
        let text = settings_text(settings)?;
        fs::create_dir_all(&self.root)?;
        atomic_write(&self.root.join("settings.json"), text.as_bytes(), false)
    }
}

/// settings.json as it is written, refused when it would not be read back.
pub(super) fn settings_text(settings: &WebSettings) -> Result<String> {
    let mut text = serde_json::to_string_pretty(settings)?;
    text.push('\n');
    if text.len() as u64 > MAX_JSON {
        bail!("settings are larger than 64 KiB");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::web::test_support::{dir, write};

    #[test]
    fn settings_default_when_absent_and_clamp_on_save() {
        let (_temp, web) = dir();
        assert_eq!(web.load_settings().0, WebSettings::default());
        let saved = web
            .save_settings(
                br#"{"theme":"../etc","accent":"red","terminal":{"fontSize":99,"scrollback":1,
                    "fontFamily":"x;}body{","lineHeight":9},"disabledMods":["ok","../no","ok"],
                    "modSettings":{"good":{"a":1},"../bad":1}}"#,
            )
            .unwrap();
        assert_eq!(saved.theme, "system");
        assert_eq!(saved.accent, None);
        assert_eq!(saved.terminal.font_size, Some(28));
        assert_eq!(saved.terminal.scrollback, 500);
        assert_eq!(saved.terminal.font_family, None);
        assert_eq!(saved.terminal.line_height, 2.0);
        assert!(
            saved.disabled_mods.is_empty(),
            "a save does not switch mods"
        );
        assert_eq!(saved.mod_settings.len(), 1);
        assert_eq!(web.load_settings().0, saved);
        // A hand edit's list is clamped on load all the same.
        write(
            &web,
            "settings.json",
            r#"{"disabledMods":["ok","../no","ok"]}"#,
        );
        assert_eq!(web.load_settings().0.disabled_mods, vec!["ok".to_owned()]);
        write(&web, "settings.json", "{}");
        // Past u8, which a hand edit could write, still parses and clamps.
        let big = web
            .save_settings(br#"{"terminal":{"fontSize":300}}"#)
            .unwrap();
        assert_eq!(big.terminal.font_size, Some(28));
    }

    #[test]
    fn a_broken_settings_file_is_reported_and_defaulted() {
        let (_temp, web) = dir();
        write(&web, "settings.json", "{ nope");
        let (settings, error) = web.load_settings();
        assert_eq!(settings, WebSettings::default());
        assert!(error.unwrap().contains("settings.json"));
        // Mods fail closed, and the page cannot overwrite the hand edit.
        write(&web, "mods/alpha/mod.js", "x();");
        assert!(web.script_hashes().is_empty());
        assert!(web.snapshot(true).mods.iter().all(|info| !info.enabled));
        assert!(web.save_settings(b"{}").is_err());
        assert_eq!(
            fs::read_to_string(web.root().join("settings.json")).unwrap(),
            "{ nope"
        );
    }

    #[test]
    fn layout_and_background_are_clamped() {
        let (_temp, web) = dir();
        let saved = web
            .save_settings(
                br#"{"layout":{"slots":{"bar":[{"widget":"clock/clock"},{"widget":"../x"}],
                    "nowhere":[{"widget":"a/b"}],"float":[]},"hidden":["a/b","a/b","bad"],
                    "sizes":{"rail":5,"files":99999,"bogus":300},"filesSide":"left"},
                    "background":{"kind":"image","value":"../etc/passwd.png","dim":400,"terminal":1},
                    "package":"../p"}"#,
            )
            .unwrap();
        assert_eq!(saved.layout.slots.len(), 1);
        assert_eq!(saved.layout.slots["bar"].len(), 1);
        assert_eq!(saved.layout.hidden, vec!["a/b".to_owned()]);
        assert_eq!(saved.layout.sizes["rail"], 220);
        assert_eq!(saved.layout.sizes["files"], 1200);
        assert!(!saved.layout.sizes.contains_key("bogus"));
        assert_eq!(saved.layout.files_side, Side::Left);
        assert_eq!(
            saved.layout.rail_side,
            Side::Left,
            "the rail defaults to the left"
        );
        assert_eq!(Layout::default().files_side, Side::Right);
        assert_eq!(saved.background.kind, BackgroundKind::None);
        assert_eq!(saved.background.dim, 95);
        assert_eq!(saved.background.terminal, 30);
        assert_eq!(saved.active_layout, None);
        let good = web
            .save_settings(br#"{"background":{"kind":"preset","value":"aurora"}}"#)
            .unwrap();
        assert_eq!(good.background.kind, BackgroundKind::Preset);
    }

    #[test]
    fn a_2_8_settings_file_reads_its_package_as_the_active_layout() {
        let (_temp, web) = dir();
        write(&web, "packages/cockpit.json", r#"{"name":"Cockpit"}"#);
        write(
            &web,
            "settings.json",
            r#"{"theme":"fjord","package":"cockpit"}"#,
        );
        let (settings, error) = web.load_settings();
        assert_eq!(error, None);
        assert_eq!(settings.active_layout.as_deref(), Some("cockpit"));
        assert!(web.check().is_empty(), "{:?}", web.check());
        // Written back under the new name.
        web.save_settings(&serde_json::to_vec(&settings).unwrap())
            .unwrap();
        let text = fs::read_to_string(web.root().join("settings.json")).unwrap();
        assert!(text.contains("\"activeLayout\": \"cockpit\""), "{text}");
        assert!(!text.contains("\"package\""), "{text}");
    }

    #[test]
    fn a_page_save_cannot_switch_mods_or_layouts() {
        // A page holding a copy from before an install, an apply or a
        // Default must not undo it by saving something else.
        let (_temp, web) = dir();
        for id in ["fresh", "skin"] {
            write(&web, &format!("mods/{id}/mod.css"), "body{}");
        }
        write(
            &web,
            "settings.json",
            r#"{"disabledMods":["fresh"],"activeLayout":"one","layoutMods":["skin"],
                "layoutTerminal":{"lineHeight":1.2},
                "layoutRestore":{"theme":"ember","accent":null,"density":"compact"}}"#,
        );
        let saved = web
            .save_settings(
                br#"{"theme":"paper","disabledMods":[],"activeLayout":null,"layoutMods":[],
                     "layoutTerminal":{"fontSize":20},"layoutRestore":null}"#,
            )
            .unwrap();
        let (on_disk, _) = web.load_settings();
        for settings in [&saved, &on_disk] {
            assert_eq!(settings.theme, "paper", "the page's own fields are saved");
            assert_eq!(settings.disabled_mods, ["fresh"], "fresh stays off");
            assert_eq!(settings.active_layout.as_deref(), Some("one"));
            assert_eq!(settings.layout_mods, ["skin"]);
            let terminal = settings.layout_terminal.clone().unwrap();
            assert_eq!(
                (terminal.font_size, terminal.line_height),
                (None, Some(1.2))
            );
            assert_eq!(settings.layout_restore.as_ref().unwrap().theme, "ember");
        }
    }

    #[test]
    fn a_partial_layout_restore_still_parses() {
        let (_temp, web) = dir();
        write(
            &web,
            "settings.json",
            r#"{"theme":"paper","layoutRestore":{"theme":"ember"}}"#,
        );
        let (settings, error) = web.load_settings();
        assert_eq!(error, None);
        assert_eq!(settings.theme, "paper");
        let restore = settings.layout_restore.unwrap();
        assert_eq!((restore.theme.as_str(), restore.accent), ("ember", None));
        assert_eq!(restore.density, Density::Comfortable);
    }

    #[test]
    fn one_bad_placement_costs_only_itself() {
        let (_temp, web) = dir();
        write(
            &web,
            "settings.json",
            r#"{"theme":"fjord","layout":{"slots":{"bar":[{"widget":"a/b"},{"widget":3},"x",
                {"widget":"c/d","options":[1]}]},"hidden":["e/f",7]}}"#,
        );
        let (settings, error) = web.load_settings();
        assert!(error.is_none(), "{error:?}");
        assert_eq!(settings.theme, "fjord");
        assert_eq!(settings.layout.slots["bar"].len(), 2);
        assert_eq!(settings.layout.hidden, vec!["e/f".to_owned()]);
    }
}
