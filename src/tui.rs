use std::io::{self, Stdout, Write};
use std::time::Duration;

use anyhow::{Result, bail};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, List, ListItem, ListState, Paragraph, Row, Table, TableState,
};

use crate::antigravity::{self, AgyModel};
use crate::config::{
    ADD_ANTIGRAVITY, Agent, AuthStyle, Config, ContextChoice, Protocol, Provider, ProviderKind,
    ReasoningEffort, Store, validate_profile_name,
};
use crate::model_catalog::{CodexSource, ModelCatalog};
use crate::model_picker::{PickerApp, PickerRequest};
use crate::remote::{RemoteBind as Bind, SafetyRung, Settings as RemoteSettings, on_off};

type Backend = CrosstermBackend<Stdout>;

pub fn run(store: &mut Store) -> Result<()> {
    // Refresh before taking over the screen so the model chooser is current.
    let catalog = ModelCatalog::load_and_refresh_if_due(&store.dir, &CodexSource::detect());
    let mut terminal = setup_terminal()?;
    let _cleanup = TerminalCleanup;
    let mut app = App::new(store.clone(), catalog);

    loop {
        terminal.draw(|frame| draw(frame, &mut app))?;
        if app.exit {
            break;
        }
        if let Some(name) = app.test.take() {
            test_profile(&mut terminal, &app.store, &name)?;
        }
        if event::poll(Duration::from_millis(250))?
            && let Event::Key(key) = event::read()?
            && key.kind == event::KeyEventKind::Press
        {
            app.handle_key(key);
        }
    }

    if !app.cancelled {
        *store = app.store;
    }
    Ok(())
}

/// Steps out of the full-screen view, shows `alc config test` for a profile
/// as edited so far, and comes back.
fn test_profile(terminal: &mut Terminal<Backend>, store: &Store, name: &str) -> Result<()> {
    disable_raw_mode()?;
    execute!(io::stdout(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    let mut out = io::stdout();
    writeln!(
        out,
        "\nTesting '{name}'. Ctrl+C quits alc config without saving.\n"
    )?;
    if let Err(error) = crate::profile_test::run(store, name, &mut out) {
        writeln!(out, "{error:#}")?;
    }
    write!(out, "\nPress Enter to go back. ")?;
    out.flush()?;
    io::stdin().read_line(&mut String::new())?;
    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen)?;
    terminal.clear()?;
    Ok(())
}

fn setup_terminal() -> Result<Terminal<Backend>> {
    enable_raw_mode()?;
    let result = (|| {
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;
        terminal.clear()?;
        Ok(terminal)
    })();
    if result.is_err() {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
    result
}

struct TerminalCleanup;

impl Drop for TerminalCleanup {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    Providers,
    Defaults,
    Remote,
    Edit,
    Model,
    ConfirmDelete,
}

impl Screen {
    /// The screens the tab strip names, in the order Tab visits them.
    ///
    /// Edit, Model and ConfirmDelete are overlays on one of these rather
    /// than destinations, so they are not listed — but they still render the
    /// strip, and `tab` keeps it pointing at where the user actually is.
    const TABS: [Self; 3] = [Self::Providers, Self::Defaults, Self::Remote];

    fn tab(self) -> Self {
        match self {
            Self::Defaults => Self::Defaults,
            Self::Remote => Self::Remote,
            Self::Providers | Self::Edit | Self::Model | Self::ConfirmDelete => Self::Providers,
        }
    }

    /// The strip's label for this tab.
    ///
    /// The third one says "Sharing" rather than "Remote" because that is the
    /// word someone hunting for share-by-default is scanning for; `alc
    /// remote` is the name of the command, not of the thing being looked up.
    fn title(self) -> &'static str {
        match self.tab() {
            Self::Defaults => "Agent defaults",
            Self::Remote => "Sharing & remote",
            _ => "Providers",
        }
    }
}

/// One toggleable remote-control setting, in the order the screen lists it.
///
/// Kept as an enum rather than an index into a Vec so that adding a row and
/// forgetting to handle it is a compile error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteRow {
    Enabled,
    AutoShare,
    Bind,
    Ceiling,
}

impl RemoteRow {
    const ALL: [Self; 4] = [Self::Enabled, Self::AutoShare, Self::Bind, Self::Ceiling];
}

struct App {
    store: Store,
    catalog: ModelCatalog,
    /// What the model row cycles through for an Antigravity profile; `None`
    /// until it is first browsed. Asking agy spawns it and goes to the
    /// network, and the default config gives everyone an Antigravity
    /// profile, so opening `alc config` must not be what pays for it.
    agy_models: Option<Vec<AgyModel>>,
    picker: Option<PickerApp>,
    screen: Screen,
    provider_selected: usize,
    default_selected: usize,
    edit: Option<EditForm>,
    /// The profile to test once the current key is handled.
    test: Option<String>,
    /// Remote control lives in its own sidecar file, so it is loaded and
    /// saved separately from `store`. `None` means the file could not be
    /// read, and the screen says so rather than offering to overwrite it.
    remote: Option<RemoteSettings>,
    remote_selected: usize,
    status: String,
    status_error: bool,
    dirty: bool,
    exit: bool,
    cancelled: bool,
}

impl App {
    fn new(store: Store, catalog: ModelCatalog) -> Self {
        let store_dir = store.dir.clone();
        Self {
            store,
            catalog,
            agy_models: None,
            picker: None,
            screen: Screen::Providers,
            provider_selected: 0,
            default_selected: 0,
            edit: None,
            test: None,
            remote: RemoteSettings::load(&store_dir).ok(),
            remote_selected: 0,
            status: "Ready. Changes are saved with s or q.".to_owned(),
            status_error: false,
            dirty: false,
            exit: false,
            cancelled: false,
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.cancelled = true;
            self.exit = true;
            return;
        }
        match self.screen {
            Screen::Providers => self.handle_providers(key),
            Screen::Defaults => self.handle_defaults(key),
            Screen::Remote => self.handle_remote(key),
            Screen::Edit => self.handle_edit(key),
            Screen::Model => self.handle_model_picker(key),
            Screen::ConfirmDelete => self.handle_delete_confirmation(key),
        }
    }

    fn handle_providers(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.move_provider(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_provider(1),
            KeyCode::Char('a') => {
                self.edit = Some(EditForm::new(self.next_profile_name()));
                self.screen = Screen::Edit;
            }
            KeyCode::Enter | KeyCode::Char('e') => {
                if let Some(name) = self.selected_provider_name() {
                    let provider = self.store.config.providers[&name].clone();
                    let has_key = self.store.credentials.api_keys.contains_key(&name);
                    self.edit = Some(EditForm::existing(name, provider, has_key));
                    self.screen = Screen::Edit;
                }
            }
            KeyCode::Char('t') => self.test = self.selected_provider_name(),
            KeyCode::Char('d') | KeyCode::Delete if self.selected_provider_name().is_some() => {
                self.screen = Screen::ConfirmDelete;
            }
            KeyCode::Tab => self.switch_tab(1),
            KeyCode::BackTab => self.switch_tab(-1),
            KeyCode::Char(digit) if self.jump_to_tab(digit) => {}
            KeyCode::Char('s') => self.save(false),
            KeyCode::Char('q') => self.save(true),
            _ => {}
        }
    }

    /// Moves to the next or previous tab, wrapping.
    ///
    /// Tab used to be a one-way trip announced only by the footer of the
    /// screen you were already on, so the sharing settings sat two blind
    /// keypresses from the opening screen and were repeatedly reported as
    /// missing from `alc config`. The strip names them; this makes the
    /// journey reversible.
    fn switch_tab(&mut self, delta: isize) {
        let tabs = Screen::TABS;
        let at = tabs
            .iter()
            .position(|screen| *screen == self.screen.tab())
            .unwrap_or(0);
        let next = (at as isize + delta).rem_euclid(tabs.len() as isize) as usize;
        self.screen = tabs[next];
    }

    /// Jumps straight to the numbered tab, if that digit names one.
    ///
    /// The strip prints the numbers, so this is a key the screen has already
    /// taught. Bound only on the tab screens: the provider form types digits
    /// into its fields, and the delete prompt answers y/n.
    fn jump_to_tab(&mut self, digit: char) -> bool {
        let Some(index) = digit.to_digit(10).and_then(|n| (n as usize).checked_sub(1)) else {
            return false;
        };
        let Some(screen) = Screen::TABS.get(index) else {
            return false;
        };
        self.screen = *screen;
        true
    }

    fn handle_defaults(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.default_selected = self.default_selected.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.default_selected = (self.default_selected + 1).min(Agent::ALL.len() - 1)
            }
            KeyCode::Left | KeyCode::Char('h') => self.cycle_default(-1),
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Enter => self.cycle_default(1),
            KeyCode::Tab => self.switch_tab(1),
            KeyCode::BackTab => self.switch_tab(-1),
            KeyCode::Char(digit) if self.jump_to_tab(digit) => {}
            KeyCode::Esc => self.screen = Screen::Providers,
            KeyCode::Char('s') => self.save(false),
            KeyCode::Char('q') => self.save(true),
            _ => {}
        }
    }

    fn handle_remote(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.remote_selected = self.remote_selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.remote_selected = (self.remote_selected + 1).min(RemoteRow::ALL.len() - 1);
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Enter | KeyCode::Char(' ') => {
                self.cycle_remote(matches!(key.code, KeyCode::Left));
            }
            KeyCode::Tab => self.switch_tab(1),
            KeyCode::BackTab => self.switch_tab(-1),
            KeyCode::Char(digit) if self.jump_to_tab(digit) => {}
            KeyCode::Esc => self.screen = Screen::Providers,
            KeyCode::Char('s') => self.save(false),
            KeyCode::Char('q') => self.save(true),
            _ => {}
        }
    }

    fn cycle_remote(&mut self, backwards: bool) {
        let Some(settings) = self.remote.as_mut() else {
            self.set_status(
                "remote.toml could not be read; fix or delete it first.",
                true,
            );
            return;
        };
        match RemoteRow::ALL[self.remote_selected] {
            RemoteRow::Enabled => settings.enabled = !settings.enabled,
            RemoteRow::AutoShare => settings.auto_share = !settings.auto_share,
            RemoteRow::Bind => {
                settings.bind = match settings.bind {
                    Bind::Loopback => Bind::Lan,
                    Bind::Lan => Bind::Loopback,
                };
            }
            RemoteRow::Ceiling => {
                let rungs = SafetyRung::ALL;
                let current = settings.ceiling();
                let at = rungs.iter().position(|rung| *rung == current).unwrap_or(0);
                let next = if backwards {
                    (at + rungs.len() - 1) % rungs.len()
                } else {
                    (at + 1) % rungs.len()
                };
                settings.max_permission = rungs[next].as_str().to_owned();
            }
        }
        self.dirty = true;
    }

    fn handle_edit(&mut self, key: KeyEvent) {
        let Some(form) = self.edit.as_mut() else {
            self.screen = Screen::Providers;
            return;
        };
        match key.code {
            KeyCode::Esc => {
                self.edit = None;
                self.screen = Screen::Providers;
                self.set_status("Edit cancelled.", false);
            }
            KeyCode::Enter => self.apply_edit(),
            KeyCode::Tab | KeyCode::Down => form.move_field(1),
            KeyCode::BackTab | KeyCode::Up => form.move_field(-1),
            KeyCode::Left | KeyCode::Right if form.browses_models() => {
                if form.provider.kind == ProviderKind::Antigravity {
                    let delta = if key.code == KeyCode::Left { -1 } else { 1 };
                    let models = self
                        .agy_models
                        .get_or_insert_with(|| antigravity::models(&self.store.dir, false).models);
                    form.step_model(models, delta);
                } else {
                    self.open_model_picker();
                }
            }
            KeyCode::Left => form.cycle(-1),
            KeyCode::Right => form.cycle(1),
            KeyCode::Backspace => form.backspace(),
            KeyCode::Delete => form.clear_current(),
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                form.clear_current()
            }
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                form.push(character)
            }
            _ => {}
        }
    }

    fn open_model_picker(&mut self) {
        let Some(form) = self.edit.as_ref() else {
            return;
        };
        let effort = form
            .provider
            .reasoning_effort
            .unwrap_or(ReasoningEffort::Medium);
        self.picker = Some(PickerApp::new(
            self.catalog.clone(),
            PickerRequest {
                model: form.provider.model.clone(),
                effort,
                choose_model: true,
                choose_effort: true,
            },
        ));
        self.screen = Screen::Model;
    }

    fn handle_model_picker(&mut self, key: KeyEvent) {
        let Some(picker) = self.picker.as_mut() else {
            self.screen = Screen::Edit;
            return;
        };
        picker.handle_key(key);
        let Some(result) = picker.take_result() else {
            return;
        };
        if let Some(selection) = result
            && let Some(form) = self.edit.as_mut()
        {
            form.provider.model = selection.model.clone();
            form.provider.reasoning_effort = Some(selection.effort);
            self.set_status(
                format!("Default model: {} / {}", selection.model, selection.effort),
                false,
            );
        }
        self.picker = None;
        self.screen = Screen::Edit;
    }

    fn handle_delete_confirmation(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('y') | KeyCode::Enter => self.delete_selected(),
            KeyCode::Char('n') | KeyCode::Esc => {
                self.screen = Screen::Providers;
                self.set_status("Delete cancelled.", false);
            }
            _ => {}
        }
    }

    fn move_provider(&mut self, delta: isize) {
        let len = self.store.config.providers.len();
        if len == 0 {
            self.provider_selected = 0;
            return;
        }
        self.provider_selected = self
            .provider_selected
            .saturating_add_signed(delta)
            .min(len - 1);
    }

    fn selected_provider_name(&self) -> Option<String> {
        self.store
            .config
            .providers
            .keys()
            .nth(self.provider_selected)
            .cloned()
    }

    fn next_profile_name(&self) -> String {
        for index in 1.. {
            let name = format!("provider-{index}");
            if !self.store.config.providers.contains_key(&name) {
                return name;
            }
        }
        unreachable!()
    }

    fn cycle_default(&mut self, delta: isize) {
        let agent = Agent::ALL[self.default_selected];
        let compatible: Vec<_> = self
            .store
            .config
            .providers
            .iter()
            .filter(|(_, provider)| provider.supports(agent))
            .map(|(name, _)| name.clone())
            .collect();
        if compatible.is_empty() {
            // agy's profile is missing from every config.toml written before
            // the antigravity kind; say which command adds it, unless the
            // name is taken and `upsert` would rewrite that profile.
            let hint = if agent == Agent::Agy
                && !self.store.config.providers.contains_key("antigravity")
            {
                format!(" To add one, {ADD_ANTIGRAVITY}.")
            } else {
                String::new()
            };
            self.set_status(
                format!("No compatible provider exists for {agent}.{hint}"),
                true,
            );
            return;
        }
        let current = self.store.config.defaults.get(agent);
        let index = compatible
            .iter()
            .position(|name| name == current)
            .unwrap_or(0);
        let next = (index as isize + delta).rem_euclid(compatible.len() as isize) as usize;
        self.store.config.defaults.set(agent, &compatible[next]);
        self.dirty = true;
        self.set_status(
            format!("Default {agent} provider: {}", compatible[next]),
            false,
        );
    }

    fn apply_edit(&mut self) {
        let Some(form) = self.edit.clone() else {
            return;
        };
        match form.validate(&self.store.config) {
            Ok(()) => {
                let original = form.original_name.clone();
                let name = form.name.clone();
                let mut candidate = self.store.clone();
                if let Some(old) = &original
                    && old != &name
                {
                    candidate.config.providers.remove(old);
                    candidate.move_key(old, &name);
                    for agent in Agent::ALL {
                        if candidate.config.defaults.get(agent) == old {
                            candidate.config.defaults.set(agent, &name);
                        }
                    }
                }
                candidate
                    .config
                    .providers
                    .insert(name.clone(), form.provider.clone());
                if form.secret_touched {
                    candidate.set_key(&name, form.secret.clone());
                }
                if let Err(error) = candidate.config.validate() {
                    self.set_status(error.to_string(), true);
                    self.edit = Some(form);
                    return;
                }
                self.store = candidate;
                self.provider_selected = self
                    .store
                    .config
                    .providers
                    .keys()
                    .position(|candidate| candidate == &name)
                    .unwrap_or(0);
                self.edit = None;
                self.screen = Screen::Providers;
                self.dirty = true;
                self.set_status(format!("Updated provider '{name}'."), false);
            }
            Err(error) => self.set_status(error.to_string(), true),
        }
    }

    fn delete_selected(&mut self) {
        let Some(name) = self.selected_provider_name() else {
            self.screen = Screen::Providers;
            return;
        };
        let defaults: Vec<_> = Agent::ALL
            .into_iter()
            .filter(|agent| {
                self.store.config.defaults.is_explicit(*agent)
                    && self.store.config.defaults.get(*agent) == name
            })
            .collect();
        if !defaults.is_empty() {
            let list = defaults
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            self.screen = Screen::Providers;
            self.set_status(
                format!("'{name}' is the default for {list}; change defaults first."),
                true,
            );
            return;
        }
        self.store.config.providers.remove(&name);
        self.store.credentials.api_keys.remove(&name);
        self.provider_selected = self
            .provider_selected
            .min(self.store.config.providers.len().saturating_sub(1));
        self.screen = Screen::Providers;
        self.dirty = true;
        self.set_status(format!("Deleted provider '{name}'."), false);
    }

    fn save(&mut self, exit_after: bool) {
        // The sidecar first: a failure there must not leave the impression
        // that everything was written.
        if let Some(settings) = &self.remote
            && let Err(error) = settings.save(&self.store.dir)
        {
            self.set_status(error.to_string(), true);
            return;
        }
        match self.store.save() {
            Ok(()) => {
                self.dirty = false;
                // Sharing lives in the sidecar, so naming only config.toml
                // told anyone who had just changed it that alc had written
                // a file which does not contain the setting. An unreadable
                // sidecar was not written, and must not be claimed.
                let sidecar = if self.remote.is_some() {
                    " and remote.toml"
                } else {
                    ""
                };
                self.set_status(
                    format!("Saved {}{sidecar}.", self.store.config_path().display()),
                    false,
                );
                if exit_after {
                    self.exit = true;
                }
            }
            Err(error) => self.set_status(error.to_string(), true),
        }
    }

    fn set_status(&mut self, message: impl Into<String>, error: bool) {
        self.status = message.into();
        self.status_error = error;
    }
}

#[derive(Clone)]
struct EditForm {
    original_name: Option<String>,
    name: String,
    provider: Provider,
    secret: String,
    secret_touched: bool,
    had_secret: bool,
    selected: usize,
}

impl EditForm {
    const FIELD_COUNT: usize = 14;

    fn new(name: String) -> Self {
        Self {
            original_name: None,
            name,
            provider: Provider::for_kind(ProviderKind::Custom),
            secret: String::new(),
            secret_touched: false,
            had_secret: false,
            selected: 0,
        }
    }

    fn existing(name: String, provider: Provider, had_secret: bool) -> Self {
        Self {
            original_name: Some(name.clone()),
            name,
            provider,
            secret: String::new(),
            secret_touched: false,
            had_secret,
            selected: 0,
        }
    }

    fn move_field(&mut self, delta: isize) {
        self.selected =
            (self.selected as isize + delta).rem_euclid(Self::FIELD_COUNT as isize) as usize;
    }

    /// Codex profiles pick their model from the synchronized catalog, and
    /// Antigravity profiles from agy's own list, instead of typing an ID by
    /// hand.
    fn browses_models(&self) -> bool {
        self.selected == 2
            && matches!(
                self.provider.kind,
                ProviderKind::Codex | ProviderKind::Antigravity
            )
    }

    /// Moves the model to the neighbouring entry of `models`. A model the
    /// list does not know starts from its head (or its tail, going left).
    fn step_model(&mut self, models: &[AgyModel], delta: isize) {
        if models.is_empty() {
            return;
        }
        let length = models.len() as isize;
        let next = match models
            .iter()
            .position(|model| model.id == self.provider.model)
        {
            Some(index) => (index as isize + delta).rem_euclid(length),
            None if delta > 0 => 0,
            None => length - 1,
        };
        self.provider.model = models[next as usize].id.clone();
    }

    /// The context-window choice, directly under the effort it qualifies.
    fn context_row(&self) -> usize {
        4
    }

    fn cycle(&mut self, delta: isize) {
        match self.selected {
            1 => {
                let index = ProviderKind::ALL
                    .iter()
                    .position(|kind| *kind == self.provider.kind)
                    .unwrap_or(0);
                let next = (index as isize + delta).rem_euclid(ProviderKind::ALL.len() as isize);
                self.provider = Provider::for_kind(ProviderKind::ALL[next as usize]);
            }
            3 => {
                let choices = [
                    None,
                    Some(ReasoningEffort::Low),
                    Some(ReasoningEffort::Medium),
                    Some(ReasoningEffort::High),
                    Some(ReasoningEffort::Xhigh),
                    Some(ReasoningEffort::Max),
                ];
                let index = choices
                    .iter()
                    .position(|effort| *effort == self.provider.reasoning_effort)
                    .unwrap_or(0);
                let next = (index as isize + delta).rem_euclid(choices.len() as isize);
                self.provider.reasoning_effort = choices[next as usize];
            }
            // Only a Codex or Antigravity profile may leave the standard
            // window; elsewhere the row is shown but holds still.
            row if row == self.context_row()
                && matches!(
                    self.provider.kind,
                    ProviderKind::Codex | ProviderKind::Antigravity
                ) =>
            {
                let index = ContextChoice::ALL
                    .iter()
                    .position(|context| *context == self.provider.context)
                    .unwrap_or(0);
                let next = (index as isize + delta).rem_euclid(ContextChoice::ALL.len() as isize);
                self.provider.context = ContextChoice::ALL[next as usize];
            }
            8 => {
                let index = Protocol::ALL
                    .iter()
                    .position(|protocol| *protocol == self.provider.protocol)
                    .unwrap_or(0);
                let next = (index as isize + delta).rem_euclid(Protocol::ALL.len() as isize);
                self.provider.protocol = Protocol::ALL[next as usize];
            }
            9 => {
                let index = AuthStyle::ALL
                    .iter()
                    .position(|auth| *auth == self.provider.auth)
                    .unwrap_or(0);
                let next = (index as isize + delta).rem_euclid(AuthStyle::ALL.len() as isize);
                self.provider.auth = AuthStyle::ALL[next as usize];
            }
            13 => self.provider.enabled = !self.provider.enabled,
            _ => {}
        }
    }

    fn push(&mut self, character: char) {
        if let Some(value) = self.current_text_mut() {
            value.push(character);
        }
    }

    fn backspace(&mut self) {
        if let Some(value) = self.current_text_mut() {
            value.pop();
        }
    }

    fn clear_current(&mut self) {
        if let Some(value) = self.current_text_mut() {
            value.clear();
        }
    }

    fn current_text_mut(&mut self) -> Option<&mut String> {
        match self.selected {
            0 => Some(&mut self.name),
            2 => Some(&mut self.provider.model),
            5 => Some(self.provider.small_model.get_or_insert_default()),
            6 => Some(self.provider.base_url.get_or_insert_default()),
            7 => Some(self.provider.anthropic_base_url.get_or_insert_default()),
            10 => Some(self.provider.api_key_env.get_or_insert_default()),
            11 => {
                if !self.secret_touched {
                    self.secret.clear();
                    self.secret_touched = true;
                }
                Some(&mut self.secret)
            }
            12 => Some(self.provider.codex_profile.get_or_insert_default()),
            _ => None,
        }
    }

    fn validate(&self, config: &Config) -> Result<()> {
        validate_profile_name(&self.name)?;
        if self.provider.kind != ProviderKind::Codex && self.provider.model.trim().is_empty() {
            bail!("Model is required for non-Codex profiles.");
        }
        if self.provider.kind == ProviderKind::Custom
            && self.provider.effective_base_url().is_none()
        {
            bail!("Custom providers need a base URL.");
        }
        if config.providers.contains_key(&self.name)
            && self.original_name.as_deref() != Some(self.name.as_str())
        {
            bail!("Provider profile '{}' already exists.", self.name);
        }
        Ok(())
    }

    fn fields(&self) -> Vec<(&'static str, String, &'static str)> {
        vec![
            ("Profile name", self.name.clone(), "text"),
            ("Kind", self.provider.kind.to_string(), "←/→"),
            (
                "Model",
                self.provider.model.clone(),
                if matches!(
                    self.provider.kind,
                    ProviderKind::Codex | ProviderKind::Antigravity
                ) {
                    "←/→ browse"
                } else {
                    "text"
                },
            ),
            (
                "Reasoning effort",
                self.provider
                    .reasoning_effort
                    .map_or_else(|| "auto".to_owned(), |effort| effort.to_string()),
                "←/→",
            ),
            (
                "Context",
                self.provider.context.to_string(),
                if matches!(
                    self.provider.kind,
                    ProviderKind::Codex | ProviderKind::Antigravity
                ) {
                    "←/→"
                } else {
                    "codex/antigravity only"
                },
            ),
            (
                "Small model",
                self.provider.small_model.clone().unwrap_or_default(),
                "optional",
            ),
            (
                "Base URL",
                self.provider.base_url.clone().unwrap_or_default(),
                "text",
            ),
            (
                "Anthropic URL",
                self.provider.anthropic_base_url.clone().unwrap_or_default(),
                "optional",
            ),
            ("Protocol", self.provider.protocol.to_string(), "←/→"),
            ("Auth", self.provider.auth.to_string(), "←/→"),
            (
                "API key env",
                self.provider.api_key_env.clone().unwrap_or_default(),
                "optional",
            ),
            (
                "Saved API key",
                if self.secret_touched {
                    "•".repeat(self.secret.chars().count().max(1))
                } else if self.had_secret {
                    "<saved; type to replace>".to_owned()
                } else {
                    "<not saved; type to add>".to_owned()
                },
                "secret",
            ),
            (
                "Codex profile",
                self.provider.codex_profile.clone().unwrap_or_default(),
                "optional",
            ),
            (
                "Enabled",
                if self.provider.enabled { "yes" } else { "no" }.to_owned(),
                "←/→",
            ),
        ]
    }
}

fn draw(frame: &mut ratatui::Frame, app: &mut App) {
    if app.screen == Screen::Model
        && let Some(picker) = &app.picker
    {
        crate::model_picker::draw(frame, picker);
        return;
    }

    let areas = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(4),
            Constraint::Min(8),
            Constraint::Length(2),
            Constraint::Length(2),
        ])
        .split(frame.area());

    let dirty = if app.dirty { " • unsaved" } else { "" };
    let header = Paragraph::new(vec![
        Line::from(vec![
            Span::styled(
                " all-code / alc config ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(dirty, Style::default().fg(Color::Yellow)),
        ]),
        tab_strip(app.screen),
        Line::from(format!(" {}", app.store.config_path().display())),
    ])
    .block(Block::default().borders(Borders::BOTTOM));
    frame.render_widget(header, areas[0]);

    match app.screen {
        Screen::Providers | Screen::ConfirmDelete => draw_providers(frame, app, areas[1]),
        Screen::Defaults => draw_defaults(frame, app, areas[1]),
        Screen::Remote => draw_remote(frame, app, areas[1]),
        Screen::Edit | Screen::Model => draw_edit(frame, app, areas[1]),
    }

    let status_style = if app.status_error {
        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Green)
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" ", status_style),
            Span::styled(&app.status, status_style),
        ])),
        areas[2],
    );

    let help = match app.screen {
        // The tab strip carries the Tab/⇧Tab hint, so these stay short
        // enough to survive an 80-column terminal: the Paragraph does not
        // wrap, and the old provider line was already 93 characters.
        Screen::Providers | Screen::ConfirmDelete => {
            " ↑↓ select  e edit  a add  t test  d delete  s save  q save+quit  Ctrl+C cancel"
        }
        Screen::Defaults => {
            " ↑↓ agent  ←→ provider  Esc providers  s save  q save+quit  Ctrl+C cancel"
        }
        Screen::Remote => {
            " ↑↓ setting  ←→/Enter change  Esc providers  s save  q save+quit  Ctrl+C cancel"
        }
        Screen::Edit => {
            " ↑↓/Tab field  ←→ choice  type/backspace edit  Ctrl+U clear  Enter apply  Esc cancel"
        }
        Screen::Model => " ↑↓ select  Enter confirm  Esc back",
    };
    frame.render_widget(
        Paragraph::new(help).style(Style::default().fg(Color::DarkGray)),
        areas[3],
    );

    if app.screen == Screen::ConfirmDelete {
        let name = app.selected_provider_name().unwrap_or_default();
        let area = centered_rect(58, 7, frame.area());
        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(format!(
                "\nDelete provider '{name}' and its saved key?\n\n[y/Enter] delete    [n/Esc] cancel"
            ))
            .alignment(Alignment::Center)
            .block(
                Block::default()
                    .title(" Confirm delete ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Red)),
            ),
            area,
        );
    }
}

/// Every screen `alc config` has, named on every frame.
///
/// The screens were only ever announced by the footer of the one you were
/// standing on — "Tab defaults" on the provider list, and nothing about
/// sharing until you had already pressed Tab once. Users concluded, reasonably,
/// that `alc config` configured providers and nothing else, and reported the
/// share-by-default setting as missing when it was two keypresses away.
fn tab_strip(current: Screen) -> Line<'static> {
    let mut spans = vec![Span::raw(" ")];
    for (index, tab) in Screen::TABS.into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled("│", Style::default().fg(Color::DarkGray)));
        }
        let style = if tab == current.tab() {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        // Numbered, because the number is also the key that jumps here -
        // the strip teaches its own shortcut instead of hiding it in a
        // footer nobody reads.
        spans.push(Span::styled(
            format!(" {} {} ", index + 1, tab.title()),
            style,
        ));
    }
    spans.push(Span::styled(
        "  Tab / ⇧Tab",
        Style::default().fg(Color::DarkGray),
    ));
    Line::from(spans)
}

fn draw_providers(frame: &mut ratatui::Frame, app: &mut App, area: Rect) {
    let header = Row::new(["Profile", "Kind", "Model", "Key", "Defaults"])
        .style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
        .bottom_margin(1);
    let rows = app.store.config.providers.iter().map(|(name, provider)| {
        let key = credential_status(app, name, provider.auth);
        let defaults = Agent::ALL
            .iter()
            .filter(|agent| app.store.config.defaults.get(**agent) == name)
            .map(|agent| agent.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let style = if provider.enabled {
            Style::default()
        } else {
            Style::default().fg(Color::DarkGray)
        };
        Row::new([
            Cell::from(name.clone()),
            Cell::from(provider.kind.to_string()),
            Cell::from(format!(
                "{} / {}",
                if provider.model.is_empty() {
                    "<Codex config>".to_owned()
                } else {
                    provider.model.clone()
                },
                provider
                    .reasoning_effort
                    .map_or_else(|| "auto".to_owned(), |effort| effort.to_string())
            )),
            Cell::from(key),
            Cell::from(defaults),
        ])
        .style(style)
    });
    let table = Table::new(
        rows,
        [
            Constraint::Length(18),
            Constraint::Length(12),
            Constraint::Min(20),
            Constraint::Length(11),
            Constraint::Length(22),
        ],
    )
    .header(header)
    .block(
        Block::default()
            .title(" Provider profiles ")
            .borders(Borders::ALL),
    )
    .row_highlight_style(
        Style::default()
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("› ");
    let mut state = TableState::default().with_selected(Some(app.provider_selected));
    frame.render_stateful_widget(table, area, &mut state);
}

/// The remote-control settings, edited in place.
///
/// Lives beside the provider screens even though it writes a different file:
/// `alc config` is where a user goes to change how alc behaves, and having
/// to know that sharing is configured somewhere else is exactly the kind of
/// thing that makes a feature go unused.
fn draw_remote(frame: &mut ratatui::Frame, app: &mut App, area: Rect) {
    let header = Row::new(["Setting", "Value", "What it does"])
        .style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
        .bottom_margin(1);

    let rows: Vec<Row> = match &app.remote {
        Some(settings) => RemoteRow::ALL
            .into_iter()
            .map(|row| {
                let (name, value, note) = match row {
                    RemoteRow::Enabled => (
                        "sharing",
                        on_off(settings.enabled).to_owned(),
                        "Whether `--share` works at all.",
                    ),
                    RemoteRow::AutoShare => {
                        // A launch shares by default only when sharing is on
                        // AND this is, so the two rows read together or not
                        // at all: a bare "on" here would promise something
                        // the next `alc claude` will not do.
                        let stranded = settings.auto_share && !settings.enabled;
                        (
                            "share by default",
                            if stranded {
                                "on (inactive)".to_owned()
                            } else {
                                on_off(settings.auto_share).to_owned()
                            },
                            if stranded {
                                "Turn sharing on above before this does anything."
                            } else {
                                "Share every session without passing --share."
                            },
                        )
                    }
                    RemoteRow::Bind => (
                        "bind",
                        settings.bind.to_string(),
                        "lan lets a phone on this network connect directly.",
                    ),
                    RemoteRow::Ceiling => (
                        "permission ceiling",
                        settings.ceiling_label(),
                        "Higher requests in the page's mode control need `alc confirm`.",
                    ),
                };
                Row::new([Cell::from(name), Cell::from(value), Cell::from(note)])
            })
            .collect(),
        None => vec![Row::new([
            Cell::from("remote.toml"),
            Cell::from("unreadable"),
            Cell::from("Fix or delete the file; alc will not overwrite it."),
        ])],
    };

    let table = Table::new(
        rows,
        [
            Constraint::Length(20),
            Constraint::Length(14),
            Constraint::Min(24),
        ],
    )
    .header(header)
    .block(
        Block::default()
            .title(" Remote control — ←→ or Enter changes the selected setting ")
            .borders(Borders::ALL),
    )
    .row_highlight_style(
        Style::default()
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("› ");
    let mut state = TableState::default().with_selected(Some(app.remote_selected));
    frame.render_stateful_widget(table, area, &mut state);
}

/// The Compatibility column for an agent's default profile.
fn default_compatibility(config: &Config, agent: Agent) -> &'static str {
    match config.providers.get(config.defaults.get(agent)) {
        Some(provider) if provider.supports(agent) => "ready",
        Some(_) => "incompatible",
        None => "missing",
    }
}

fn draw_defaults(frame: &mut ratatui::Frame, app: &mut App, area: Rect) {
    let header = Row::new(["Agent", "Default provider", "Compatibility"])
        .style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
        .bottom_margin(1);
    let rows = Agent::ALL.into_iter().map(|agent| {
        let name = app.store.config.defaults.get(agent);
        Row::new([
            Cell::from(agent.to_string()),
            Cell::from(name.to_owned()),
            Cell::from(default_compatibility(&app.store.config, agent)),
        ])
    });
    let table = Table::new(
        rows,
        [
            Constraint::Length(16),
            Constraint::Length(28),
            Constraint::Min(16),
        ],
    )
    .header(header)
    .block(
        Block::default()
            .title(" Agent defaults — Left/Right cycles compatible profiles ")
            .borders(Borders::ALL),
    )
    .row_highlight_style(
        Style::default()
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("› ");
    let mut state = TableState::default().with_selected(Some(app.default_selected));
    frame.render_stateful_widget(table, area, &mut state);
}

fn draw_edit(frame: &mut ratatui::Frame, app: &mut App, area: Rect) {
    let Some(form) = &app.edit else {
        return;
    };
    let items = form
        .fields()
        .into_iter()
        .enumerate()
        .map(|(row, (label, value, hint))| {
            // agy's ids encode the effort tier; its own label says it in
            // words, so an Antigravity profile's model row shows it, dim.
            let model_label = (row == 2 && form.provider.kind == ProviderKind::Antigravity)
                .then(|| {
                    // Before the first browse the shipped list names the
                    // models; it costs a parse, not a process.
                    let bundled;
                    let models = match app.agy_models.as_deref() {
                        Some(models) => models,
                        None => {
                            bundled = antigravity::bundled();
                            &bundled
                        }
                    };
                    models
                        .iter()
                        .find(|model| model.id == value)
                        .map(|model| format!("  {}", model.label))
                })
                .flatten()
                .map(|label| Span::styled(label, Style::default().fg(Color::DarkGray)));
            let mut spans = vec![
                Span::styled(format!("{label:<18}"), Style::default().fg(Color::Cyan)),
                Span::raw(if value.is_empty() { "<empty>" } else { &value }.to_owned()),
            ];
            spans.extend(model_label);
            spans.push(Span::styled(
                format!("  [{hint}]"),
                Style::default().fg(Color::DarkGray),
            ));
            ListItem::new(Line::from(spans))
        });
    let list = List::new(items)
        .block(
            Block::default()
                .title(if form.original_name.is_some() {
                    " Edit provider — Enter applies all fields "
                } else {
                    " Add provider — Enter applies all fields "
                })
                .borders(Borders::ALL),
        )
        .highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("› ");
    let mut state = ListState::default().with_selected(Some(form.selected));
    frame.render_stateful_widget(list, area, &mut state);
}

fn credential_status(app: &App, name: &str, auth: AuthStyle) -> String {
    let provider = &app.store.config.providers[name];
    if provider
        .api_key_env
        .as_deref()
        .and_then(|variable| std::env::var(variable).ok())
        .is_some_and(|value| !value.is_empty())
    {
        "environment".to_owned()
    } else if app.store.credentials.api_keys.contains_key(name) {
        "saved".to_owned()
    } else if matches!(auth, AuthStyle::Native | AuthStyle::None) {
        "not needed".to_owned()
    } else if provider.kind == ProviderKind::Anthropic {
        "native/key".to_owned()
    } else {
        "missing".to_owned()
    }
}

fn centered_rect(percent_x: u16, height: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(0),
            Constraint::Length(height.min(area.height)),
            Constraint::Min(0),
        ])
        .split(area);
    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1]);
    horizontal[1]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Credentials};
    use crate::model_catalog::ModelCatalog;
    use ratatui::backend::TestBackend;
    use std::path::PathBuf;

    fn app_editing_codex(model: &str) -> App {
        let store = Store {
            dir: PathBuf::from("test"),
            config: Config::default(),
            credentials: Credentials::default(),
        };
        let mut provider = Provider::for_kind(ProviderKind::Codex);
        provider.model = model.to_owned();
        let mut app = App::new(store, ModelCatalog::built_in());
        let mut form = EditForm::existing("codex".to_owned(), provider, false);
        form.selected = 2;
        app.edit = Some(form);
        app.screen = Screen::Edit;
        app
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    #[test]
    fn t_asks_for_a_test_of_the_selected_profile_only_on_the_provider_list() {
        let mut app = app_editing_codex("m");
        app.edit = None;
        app.screen = Screen::Providers;
        press(&mut app, KeyCode::Down);
        let selected = app.selected_provider_name();
        assert!(selected.is_some());
        press(&mut app, KeyCode::Char('t'));
        assert_eq!(app.test.take(), selected);
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Char('t'));
        assert_eq!(app.test, None);
    }

    /// Shift+Tab reaches crossterm as `BackTab` carrying the shift modifier,
    /// which `press` cannot express.
    fn shift_tab(app: &mut App) {
        app.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    }

    fn rendered(app: &mut App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(96, 24)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    fn app_on_remote_screen(dir: &std::path::Path) -> App {
        let store = Store {
            dir: dir.to_owned(),
            config: Config::default(),
            credentials: Credentials::default(),
        };
        let mut app = App::new(store, ModelCatalog::built_in());
        app.screen = Screen::Remote;
        app
    }

    /// Sharing is configured in a sidecar file, but a user looking for it
    /// goes to `alc config`. Having to know it lives somewhere else is
    /// exactly what makes a feature go unused.
    #[test]
    fn the_config_screen_can_turn_sharing_on_by_default() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = app_on_remote_screen(temp.path());
        assert!(!app.remote.as_ref().unwrap().auto_share);

        app.remote_selected = 1;
        press(&mut app, KeyCode::Right);

        assert!(app.remote.as_ref().unwrap().auto_share);
        assert!(app.dirty, "the change should be pending a save");
    }

    #[test]
    fn saving_the_config_screen_writes_the_sidecar() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = app_on_remote_screen(temp.path());
        app.remote_selected = 1;
        press(&mut app, KeyCode::Right);
        app.save(false);

        let reloaded = RemoteSettings::load(temp.path()).unwrap();
        assert!(reloaded.auto_share, "auto_share did not reach remote.toml");
    }

    #[test]
    fn the_bind_setting_toggles_between_loopback_and_the_network() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = app_on_remote_screen(temp.path());
        app.remote_selected = 2;

        press(&mut app, KeyCode::Right);
        assert_eq!(app.remote.as_ref().unwrap().bind, Bind::Lan);
        press(&mut app, KeyCode::Right);
        assert_eq!(app.remote.as_ref().unwrap().bind, Bind::Loopback);
    }

    #[test]
    fn the_permission_ceiling_cycles_through_every_rung() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = app_on_remote_screen(temp.path());
        app.remote_selected = 3;

        let mut seen = vec![app.remote.as_ref().unwrap().max_permission.clone()];
        for _ in 0..SafetyRung::ALL.len() {
            press(&mut app, KeyCode::Right);
            seen.push(app.remote.as_ref().unwrap().max_permission.clone());
        }
        // A full cycle returns to where it started, and passes through
        // every rung on the way.
        assert_eq!(seen.first(), seen.last());
        for rung in SafetyRung::ALL {
            assert!(seen.contains(&rung.as_str().to_owned()), "missed {rung}");
        }
    }

    /// The complaint this screen kept generating was "`alc config` only
    /// configures models" — true of everything the opening frame showed.
    /// Whatever else changes here, the first thing a user sees must name the
    /// screen that owns sharing.
    #[test]
    fn the_opening_frame_advertises_the_sharing_screen() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = app_on_remote_screen(temp.path());
        app.screen = Screen::Providers;

        let screen = rendered(&mut app);
        assert!(
            screen.contains("Sharing"),
            "the provider screen never names the sharing tab:\n{screen}"
        );
        assert!(
            screen.contains("Agent defaults"),
            "the provider screen never names the defaults tab:\n{screen}"
        );
    }

    /// Tab and Esc used to share one match arm on this screen. Splitting
    /// them so Tab could cycle is the one edit here that could silently
    /// change behaviour, and nothing pinned Esc before.
    #[test]
    fn esc_still_returns_to_the_provider_list_from_remote() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = app_on_remote_screen(temp.path());

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Providers);
    }

    #[test]
    fn the_numbers_in_the_strip_jump_to_the_screen_they_label() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = app_on_remote_screen(temp.path());
        app.screen = Screen::Providers;

        press(&mut app, KeyCode::Char('3'));
        assert_eq!(app.screen, Screen::Remote);
        press(&mut app, KeyCode::Char('1'));
        assert_eq!(app.screen, Screen::Providers);

        // Digits that name no tab must fall through to the existing keys
        // rather than moving anywhere.
        press(&mut app, KeyCode::Char('0'));
        assert_eq!(app.screen, Screen::Providers);
        press(&mut app, KeyCode::Char('4'));
        assert_eq!(app.screen, Screen::Providers);
    }

    /// The provider form types digits into its fields, so the jump must not
    /// reach it — `alc config` has to stay able to enter a port or a model
    /// name containing a number.
    #[test]
    fn digits_are_still_text_inside_the_provider_form() {
        let mut app = app_editing_codex("gpt-5.6-luna");
        press(&mut app, KeyCode::Char('3'));

        assert_eq!(app.screen, Screen::Edit);
        assert!(
            app.edit.as_ref().unwrap().provider.model.ends_with('3'),
            "the digit was swallowed instead of typed"
        );
    }

    #[test]
    fn shift_tab_walks_the_screens_backwards() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = app_on_remote_screen(temp.path());
        app.screen = Screen::Providers;

        shift_tab(&mut app);
        assert_eq!(app.screen, Screen::Remote);
        shift_tab(&mut app);
        assert_eq!(app.screen, Screen::Defaults);
        shift_tab(&mut app);
        assert_eq!(app.screen, Screen::Providers);
    }

    /// Editing a provider is a detour from the provider list, not a fourth
    /// screen, so the strip must not go blank while the form is open.
    #[test]
    fn an_overlay_keeps_the_strip_on_the_tab_it_belongs_to() {
        for screen in [Screen::Edit, Screen::Model, Screen::ConfirmDelete] {
            assert_eq!(screen.tab(), Screen::Providers, "{screen:?}");
        }
    }

    /// `shares_by_default` is `enabled && auto_share`. A row that says "on"
    /// while sharing is off promises a mirrored session the next launch will
    /// not produce.
    #[test]
    fn share_by_default_reads_as_inactive_while_sharing_is_off() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = app_on_remote_screen(temp.path());
        let settings = app.remote.as_mut().unwrap();
        settings.enabled = false;
        settings.auto_share = true;

        let screen = rendered(&mut app);
        assert!(
            screen.contains("on (inactive)"),
            "share-by-default did not admit it is doing nothing:\n{screen}"
        );
    }

    #[test]
    fn tab_reaches_the_remote_screen_from_the_provider_list() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = app_on_remote_screen(temp.path());
        app.screen = Screen::Providers;
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.screen, Screen::Defaults);
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.screen, Screen::Remote);
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.screen, Screen::Providers);
    }

    /// A settings file alc cannot parse is never silently replaced with
    /// defaults: these values are a security posture, and overwriting them
    /// because of a typo would be the worst possible response.
    #[test]
    fn an_unreadable_settings_file_is_reported_rather_than_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("remote.toml"), "bind = yes please\n").unwrap();
        let mut app = app_on_remote_screen(temp.path());
        assert!(app.remote.is_none());

        press(&mut app, KeyCode::Right);
        assert!(app.status_error, "{}", app.status);
        assert!(!app.dirty);

        app.save(false);
        let raw = std::fs::read_to_string(temp.path().join("remote.toml")).unwrap();
        assert!(
            raw.contains("yes please"),
            "the broken file was overwritten"
        );
    }

    /// A config.toml from before the antigravity kind has no profile for
    /// agy. That is an upgrade, not a broken profile, and the defaults
    /// screen says what is missing and which command adds it.
    #[test]
    fn the_defaults_screen_names_the_missing_antigravity_profile_and_its_command() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = app_on_remote_screen(temp.path());
        app.store.config.providers.remove("antigravity");
        app.screen = Screen::Defaults;
        assert_eq!(
            default_compatibility(&app.store.config, Agent::Agy),
            "missing"
        );
        let screen = rendered(&mut app);
        assert!(screen.contains("missing"), "{screen}");
        assert!(!screen.contains("incompatible"), "{screen}");

        // agy also runs on the Codex login and, through the bridge, on any
        // provider with an API; without one there is nothing to step to.
        app.store
            .config
            .providers
            .retain(|_, provider| !provider.supports(Agent::Agy));
        app.default_selected = Agent::ALL.iter().position(|a| *a == Agent::Agy).unwrap();
        press(&mut app, KeyCode::Right);
        assert!(app.status_error);
        assert!(app.status.contains(ADD_ANTIGRAVITY), "{}", app.status);
        assert!(!app.dirty);
    }

    #[test]
    fn a_profile_named_antigravity_of_another_kind_is_incompatible_and_gets_no_upsert_hint() {
        let temp = tempfile::tempdir().unwrap();
        let mut app = app_on_remote_screen(temp.path());
        // A custom profile with no URL offers agy nothing to translate to.
        app.store.config.providers.insert(
            "antigravity".to_owned(),
            Provider::for_kind(ProviderKind::Custom),
        );
        app.screen = Screen::Defaults;
        assert_eq!(
            default_compatibility(&app.store.config, Agent::Agy),
            "incompatible"
        );
        // agy also runs on the Codex login and, through the bridge, on any
        // provider with an API; without one there is nothing to step to.
        app.store
            .config
            .providers
            .retain(|_, provider| !provider.supports(Agent::Agy));
        app.default_selected = Agent::ALL.iter().position(|a| *a == Agent::Agy).unwrap();
        press(&mut app, KeyCode::Right);
        assert!(app.status_error);
        assert!(!app.status.contains("upsert antigravity"), "{}", app.status);
    }

    #[test]
    fn the_model_field_browses_the_catalog_for_codex_providers() {
        let mut app = app_editing_codex("gpt-5.6-luna");
        press(&mut app, KeyCode::Right);
        assert_eq!(app.screen, Screen::Model);
    }

    fn app_editing_antigravity(model: &str) -> App {
        let mut app = app_editing_codex("unused");
        let mut provider = Provider::for_kind(ProviderKind::Antigravity);
        provider.model = model.to_owned();
        let mut form = EditForm::existing("agy".to_owned(), provider, false);
        form.selected = 2;
        app.edit = Some(form);
        // Loaded up front so a test never reaches for the real agy.
        app.agy_models = Some(antigravity::bundled());
        app
    }

    /// Asking agy is a process spawn and a network call, and the default
    /// config carries an Antigravity profile for everyone, so the list is
    /// fetched only once someone actually browses it.
    #[test]
    fn the_antigravity_list_is_loaded_on_the_first_browse() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("antigravity-models.json"),
            format!(
                r#"{{"schema_version":1,"source":"agy models","refreshed_at":{},"models":[{{"id":"only-from-the-cache","label":"Cached"}}]}}"#,
                crate::usage::ledger::now_unix()
            ),
        )
        .unwrap();
        let mut app = app_editing_antigravity("claude-opus-5-5-high");
        app.store.dir = temp.path().to_path_buf();
        app.agy_models = None;
        assert!(
            App::new(app.store.clone(), ModelCatalog::built_in())
                .agy_models
                .is_none(),
            "opening alc config asks agy for nothing"
        );

        press(&mut app, KeyCode::Right);
        assert_eq!(
            app.edit.as_ref().unwrap().provider.model,
            "only-from-the-cache"
        );
        assert!(app.agy_models.is_some());
    }

    #[test]
    fn the_model_field_cycles_the_antigravity_list_in_place() {
        let mut app = app_editing_antigravity("claude-opus-5-5-high");
        app.edit.as_mut().unwrap().provider.reasoning_effort = Some(ReasoningEffort::Low);
        press(&mut app, KeyCode::Right);
        assert_eq!(app.screen, Screen::Edit, "no Codex picker for agy");
        let form = app.edit.as_ref().unwrap();
        assert_eq!(form.provider.model, "claude-opus-5-5-medium");
        assert_eq!(
            form.provider.reasoning_effort,
            Some(ReasoningEffort::Low),
            "effort stays its own row"
        );

        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Left);
        assert_eq!(
            app.edit.as_ref().unwrap().provider.model,
            "gpt-oss-120b-medium"
        );
    }

    #[test]
    fn an_unlisted_antigravity_model_starts_browsing_at_the_head() {
        let mut app = app_editing_antigravity("something-agy-added-later");
        press(&mut app, KeyCode::Right);
        assert_eq!(
            app.edit.as_ref().unwrap().provider.model,
            "claude-opus-5-5-high"
        );
    }

    #[test]
    fn the_antigravity_model_row_shows_its_label() {
        let mut app = app_editing_antigravity("gemini-3.8-flash-low");
        let screen = rendered(&mut app);
        assert!(screen.contains("Gemini 3.8 Flash (Low)"), "{screen}");
        assert!(screen.contains("←/→ browse"), "{screen}");
    }

    #[test]
    fn other_provider_kinds_keep_typing_their_model_name() {
        let mut app = app_editing_codex("gpt-5.6-luna");
        app.edit.as_mut().unwrap().provider.kind = ProviderKind::Openrouter;
        press(&mut app, KeyCode::Right);
        assert_eq!(app.screen, Screen::Edit);
    }

    #[test]
    fn choosing_a_model_fills_in_the_provider_form() {
        let mut app = app_editing_codex("gpt-6-astra");
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);

        let form = app.edit.as_ref().expect("edit form");
        assert_eq!(form.provider.model, "gpt-6-sol");
        assert_eq!(
            form.provider.reasoning_effort,
            Some(ReasoningEffort::Medium)
        );
        assert_eq!(app.screen, Screen::Edit);
    }

    #[test]
    fn changing_kind_applies_kind_defaults() {
        let mut form = EditForm::new("test".to_owned());
        form.selected = 1;
        while form.provider.kind != ProviderKind::Ollama {
            form.cycle(1);
        }
        assert_eq!(form.provider.protocol, Protocol::Dual);
        assert_eq!(form.provider.model, "qwen3-coder");
    }

    #[test]
    fn secret_is_not_loaded_into_edit_text() {
        let form = EditForm::existing(
            "openai".to_owned(),
            Provider::for_kind(ProviderKind::Openai),
            true,
        );
        assert!(form.secret.is_empty());
        assert!(form.fields()[11].1.contains("saved"));
    }

    #[test]
    fn reasoning_effort_cycles_from_auto_through_max() {
        let mut form = EditForm::new("test".to_owned());
        form.selected = 3;
        assert_eq!(form.provider.reasoning_effort, None);
        form.cycle(1);
        assert_eq!(form.provider.reasoning_effort, Some(ReasoningEffort::Low));
        for _ in 0..4 {
            form.cycle(1);
        }
        assert_eq!(form.provider.reasoning_effort, Some(ReasoningEffort::Max));
        form.cycle(1);
        assert_eq!(form.provider.reasoning_effort, None);
    }

    fn codex_form() -> EditForm {
        EditForm::existing(
            "codex".to_owned(),
            Provider::for_kind(ProviderKind::Codex),
            false,
        )
    }

    #[test]
    fn context_cycles_between_standard_and_max_on_a_codex_profile() {
        let mut form = codex_form();
        form.selected = form.context_row();
        assert_eq!(form.provider.context, ContextChoice::Standard);
        form.cycle(1);
        assert_eq!(form.provider.context, ContextChoice::Max);
        form.cycle(1);
        assert_eq!(form.provider.context, ContextChoice::Standard);
        // Left wraps the other way round.
        form.cycle(-1);
        assert_eq!(form.provider.context, ContextChoice::Max);
    }

    /// The row sits next to the effort it qualifies, and says what it holds.
    #[test]
    fn the_context_row_follows_reasoning_effort() {
        let mut form = codex_form();
        form.provider.context = ContextChoice::Max;
        let fields = form.fields();
        assert_eq!(fields[form.context_row() - 1].0, "Reasoning effort");
        assert_eq!(fields[form.context_row()].0, "Context");
        assert_eq!(fields[form.context_row()].1, "max");
        assert_eq!(fields[form.context_row()].2, "←/→");
    }

    /// An Antigravity profile may open its family's maximum window too, as
    /// `alc config upsert --context` lets it.
    #[test]
    fn context_cycles_between_standard_and_max_on_an_antigravity_profile() {
        let mut form = EditForm::existing(
            "antigravity".to_owned(),
            Provider::for_kind(ProviderKind::Antigravity),
            false,
        );
        form.selected = form.context_row();
        assert_eq!(form.fields()[form.context_row()].2, "←/→");
        assert_eq!(form.provider.context, ContextChoice::Standard);
        form.cycle(1);
        assert_eq!(form.provider.context, ContextChoice::Max);
        form.cycle(1);
        assert_eq!(form.provider.context, ContextChoice::Standard);
        form.cycle(-1);
        assert_eq!(form.provider.context, ContextChoice::Max);
    }

    /// Only a Codex or Antigravity profile may leave the standard window, so
    /// on any other kind the row is shown but cannot be changed.
    #[test]
    fn the_context_row_is_read_only_off_codex_and_antigravity() {
        let mut form = EditForm::new("test".to_owned());
        assert_ne!(form.provider.kind, ProviderKind::Codex);
        assert_ne!(form.provider.kind, ProviderKind::Antigravity);
        form.selected = form.context_row();
        form.cycle(1);
        assert_eq!(form.provider.context, ContextChoice::Standard);
        form.cycle(-1);
        assert_eq!(form.provider.context, ContextChoice::Standard);
        assert_eq!(
            form.fields()[form.context_row()].2,
            "codex/antigravity only"
        );
    }

    /// Every row the form draws is one the cursor can reach, and no further.
    #[test]
    fn the_cursor_reaches_every_field_and_wraps() {
        let mut form = codex_form();
        assert_eq!(form.fields().len(), EditForm::FIELD_COUNT);
        form.move_field(-1);
        assert_eq!(form.selected, EditForm::FIELD_COUNT - 1);
        assert_eq!(form.fields()[form.selected].0, "Enabled");
    }

    /// The rows after the new one moved down by one; the keys that act on
    /// them must have moved with them.
    #[test]
    fn rows_after_context_keep_their_behaviour() {
        let mut form = codex_form();
        let label = |form: &EditForm| form.fields()[form.selected].0;

        form.selected = 5;
        assert_eq!(label(&form), "Small model");
        form.push('s');
        assert_eq!(form.provider.small_model.as_deref(), Some("s"));

        form.selected = 8;
        assert_eq!(label(&form), "Protocol");
        let protocol = form.provider.protocol;
        form.cycle(1);
        assert_ne!(form.provider.protocol, protocol);

        form.selected = 9;
        assert_eq!(label(&form), "Auth");
        let auth = form.provider.auth;
        form.cycle(1);
        assert_ne!(form.provider.auth, auth);

        form.selected = 11;
        assert_eq!(label(&form), "Saved API key");
        form.push('k');
        assert_eq!(form.secret, "k");

        form.selected = 12;
        assert_eq!(label(&form), "Codex profile");
        form.push('p');
        assert_eq!(form.provider.codex_profile.as_deref(), Some("p"));

        form.selected = 13;
        assert_eq!(label(&form), "Enabled");
        let enabled = form.provider.enabled;
        form.cycle(1);
        assert_ne!(form.provider.enabled, enabled);
    }
}
