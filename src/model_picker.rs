use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};

use crate::config::ReasoningEffort;
use crate::model_catalog::{ModelCatalog, ModelInfo};

#[derive(Debug, Clone)]
pub struct PickerRequest {
    pub model: String,
    pub effort: ReasoningEffort,
    pub choose_model: bool,
    pub choose_effort: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeSelection {
    pub model: String,
    pub effort: ReasoningEffort,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Model,
    Effort,
}

pub struct PickerApp {
    catalog: ModelCatalog,
    stage: Stage,
    model_selected: usize,
    initial_model_selected: Option<usize>,
    /// The effort under the cursor. Kept as a value rather than a row: the
    /// rows on offer change with the model (only GPT-6.3 Astra lists
    /// `persistent`, the Lunas stop at `max`).
    effort: ReasoningEffort,
    choose_model: bool,
    choose_effort: bool,
    fixed_model: String,
    result: Option<Option<RuntimeSelection>>,
}

impl PickerApp {
    pub fn new(catalog: ModelCatalog, request: PickerRequest) -> Self {
        let initial_model_selected = catalog
            .models
            .iter()
            .position(|model| model.id == request.model);
        // Falls back to the head of the catalog rather than to a slug
        // written down here: a literal is one more place alc has to be
        // taught about a new model, and the last copy of that mistake is the
        // reason this whole catalog was rebuilt.
        let model_selected = initial_model_selected.unwrap_or(0);
        let stage = if request.choose_model {
            Stage::Model
        } else {
            Stage::Effort
        };
        let mut app = Self {
            catalog,
            stage,
            model_selected,
            initial_model_selected,
            effort: request.effort,
            choose_model: request.choose_model,
            choose_effort: request.choose_effort,
            fixed_model: request.model,
            result: None,
        };
        if app.stage == Stage::Effort {
            app.settle_effort();
        }
        app
    }

    /// The efforts offered for the selected model, in alc's order: the ones
    /// its catalog entry lists, or every effort for a model the catalog does
    /// not know (its provider decides, not alc).
    fn efforts(&self) -> Vec<ReasoningEffort> {
        match self.selected_model() {
            Some(model) if !model.supported_efforts.is_empty() => ReasoningEffort::ALL
                .into_iter()
                .filter(|effort| model.supported_efforts.contains(effort))
                .collect(),
            _ => ReasoningEffort::ALL.to_vec(),
        }
    }

    fn effort_index(&self) -> usize {
        self.efforts()
            .iter()
            .position(|effort| *effort == self.effort)
            .unwrap_or(0)
    }

    /// Moves the cursor onto an effort the selected model offers: its own
    /// default, else medium, else the first one listed. A saved effort the
    /// model does not serve would otherwise be returned without ever having
    /// been on screen.
    fn settle_effort(&mut self) {
        let efforts = self.efforts();
        if efforts.contains(&self.effort) {
            return;
        }
        let default = self.selected_model().map(|model| model.default_effort);
        self.effort = default
            .filter(|effort| efforts.contains(effort))
            .or_else(|| {
                efforts
                    .contains(&ReasoningEffort::Medium)
                    .then_some(ReasoningEffort::Medium)
            })
            .or_else(|| efforts.first().copied())
            .unwrap_or(ReasoningEffort::Medium);
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.result = Some(None);
            return;
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.move_selected(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_selected(1),
            KeyCode::Char(character @ '1'..='9') => {
                let index = character.to_digit(10).unwrap_or(1) as usize - 1;
                self.select_index(index);
            }
            KeyCode::Enter => self.advance(),
            KeyCode::Esc => {
                if self.stage == Stage::Effort && self.choose_model {
                    self.stage = Stage::Model;
                } else {
                    self.result = Some(None);
                }
            }
            _ => {}
        }
    }

    fn move_selected(&mut self, delta: isize) {
        match self.stage {
            Stage::Model => {
                let length = self.catalog.models.len();
                if length > 0 {
                    self.model_selected =
                        (self.model_selected as isize + delta).rem_euclid(length as isize) as usize;
                }
            }
            Stage::Effort => {
                let efforts = self.efforts();
                if !efforts.is_empty() {
                    let next =
                        (self.effort_index() as isize + delta).rem_euclid(efforts.len() as isize);
                    self.effort = efforts[next as usize];
                }
            }
        }
    }

    fn select_index(&mut self, index: usize) {
        match self.stage {
            Stage::Model if index < self.catalog.models.len() => self.model_selected = index,
            Stage::Effort => {
                if let Some(effort) = self.efforts().get(index) {
                    self.effort = *effort;
                }
            }
            _ => {}
        }
    }

    fn advance(&mut self) {
        if self.stage == Stage::Model && self.choose_effort {
            if self.initial_model_selected != Some(self.model_selected)
                && let Some(model) = self.selected_model()
            {
                self.effort = model.default_effort;
            }
            self.settle_effort();
            self.stage = Stage::Effort;
            return;
        }
        let model = if self.choose_model {
            self.catalog.models[self.model_selected].id.clone()
        } else {
            self.fixed_model.clone()
        };
        self.result = Some(Some(RuntimeSelection {
            model,
            effort: self.effort,
        }));
    }

    /// The finished selection, or `None` when the user cancelled. Returns
    /// `None` overall while the picker is still open.
    pub fn take_result(&mut self) -> Option<Option<RuntimeSelection>> {
        self.result.take()
    }

    fn selected_model(&self) -> Option<&ModelInfo> {
        if self.choose_model {
            self.catalog.models.get(self.model_selected)
        } else {
            self.catalog.find(&self.fixed_model)
        }
    }
}

pub fn draw(frame: &mut ratatui::Frame, app: &PickerApp) {
    let areas = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(4),
            Constraint::Min(10),
            Constraint::Length(3),
        ])
        .split(frame.area());

    let step = match (app.choose_model, app.choose_effort, app.stage) {
        (true, true, Stage::Model) => "Step 1/2 - choose a GPT model",
        (true, true, Stage::Effort) => "Step 2/2 - choose reasoning effort",
        (true, false, _) => "Choose a GPT model",
        (false, true, _) => "Choose reasoning effort",
        (false, false, _) => "Review selection",
    };
    let header = Paragraph::new(vec![
        Line::from(vec![
            Span::styled(
                " alc config / Codex -> Claude ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {step}"), Style::default().fg(Color::Yellow)),
        ]),
        Line::from(" Arrow keys or j/k to move; number keys select directly."),
        Line::from(format!(" Catalog: {}", app.catalog.source)),
    ])
    .block(Block::default().borders(Borders::BOTTOM));
    frame.render_widget(header, areas[0]);

    match app.stage {
        Stage::Model => draw_models(frame, app, areas[1]),
        Stage::Effort => draw_efforts(frame, app, areas[1]),
    }

    let model = if app.choose_model {
        app.selected_model()
            .map(|model| model.id.as_str())
            .unwrap_or("<unknown>")
    } else {
        &app.fixed_model
    };
    let effort = app.effort;
    let footer = Paragraph::new(vec![
        Line::from(format!(" Default: {model} / {effort}")),
        Line::from(" Enter: confirm    Esc: back/cancel"),
    ])
    .style(Style::default().fg(Color::Green))
    .alignment(Alignment::Center)
    .block(Block::default().borders(Borders::TOP));
    frame.render_widget(footer, areas[2]);
}

fn draw_models(frame: &mut ratatui::Frame, app: &PickerApp, area: Rect) {
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
        .split(area);
    // Badged by position, not by slug. The catalog is already ordered most
    // capable first - that order is what
    // `agents::claude_settings::codex_document` hands Claude Code's `opus` and
    // `haiku` aliases - so a model that shipped this morning gets an honest
    // badge instead of reading `[custom]` on the day it arrives, which is how
    // the old slug list told users a real model was something unofficial.
    let last = app.catalog.models.len().saturating_sub(1);
    let items = app.catalog.models.iter().enumerate().map(|(index, model)| {
        let badge = match index {
            0 => "frontier",
            index if index == last => "budget",
            _ => "balanced",
        };
        ListItem::new(vec![
            Line::from(format!("{}. {}  [{badge}]", index + 1, model.name)),
            Line::from(Span::styled(
                format!("   {}", model.id),
                Style::default().fg(Color::DarkGray),
            )),
        ])
    });
    let list = List::new(items)
        .block(Block::default().title(" Models ").borders(Borders::ALL))
        .highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("> ");
    let mut state = ListState::default().with_selected(Some(app.model_selected));
    frame.render_stateful_widget(list, columns[0], &mut state);

    let selected = app.selected_model();
    let details = selected.map_or_else(
        || vec![Line::from("No model available.")],
        |model| {
            vec![
                Line::from(Span::styled(
                    &model.name,
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(model.description.as_str()),
                Line::from(""),
                Line::from(beginner_model_hint(&model.id)),
                Line::from(""),
                Line::from(format!("Codex default effort: {}", model.default_effort)),
                Line::from(format!(
                    "Codex context window: {}K tokens",
                    model.context_window / 1_000
                )),
            ]
        },
    );
    frame.render_widget(
        Paragraph::new(details).wrap(Wrap { trim: true }).block(
            Block::default()
                .title(" Beginner guide ")
                .borders(Borders::ALL),
        ),
        columns[1],
    );
}

fn draw_efforts(frame: &mut ratatui::Frame, app: &PickerApp, area: Rect) {
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
        .split(area);
    // Keep the generic Medium recommendation for a fixed model the catalog
    // does not know, rather than borrowing another model's default.
    let recommended_effort = app
        .selected_model()
        .map_or(ReasoningEffort::Medium, |model| model.default_effort);
    let items = app
        .efforts()
        .into_iter()
        .enumerate()
        .map(|(index, effort)| {
            let recommended = (effort == recommended_effort).then_some("  [recommended]");
            ListItem::new(format!(
                "{}. {}{}",
                index + 1,
                effort,
                recommended.unwrap_or_default()
            ))
        });
    let list = List::new(items)
        .block(
            Block::default()
                .title(" Reasoning effort ")
                .borders(Borders::ALL),
        )
        .highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("> ");
    let mut state = ListState::default().with_selected(Some(app.effort_index()));
    frame.render_stateful_widget(list, columns[0], &mut state);

    let effort = app.effort;
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(Span::styled(
                effort.to_string(),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(effort_description(effort)),
            Line::from(""),
            Line::from("Higher effort can improve difficult work, but uses more time and quota."),
        ])
        .wrap(Wrap { trim: true })
        .block(
            Block::default()
                .title(" What this means ")
                .borders(Borders::ALL),
        ),
        columns[1],
    );
}

fn beginner_model_hint(model: &str) -> &'static str {
    match model {
        "gpt-6-luna" => "Best for quick fixes, repetitive work, and keeping usage low.",
        "gpt-6.3-astra" => "Best starting point: the most capable model, for most coding sessions.",
        "gpt-6.2-sol" => "Fast and dependable for everyday coding.",
        "gpt-6.2-astra" => "Previous generation. Complex coding and professional work.",
        "gpt-6.1-terra" => "A balanced choice for everyday coding at lower usage.",
        "gpt-6.1-sol" => "Previous generation. Workhorse for everyday coding.",
        "gpt-6-astra" => "Previous generation. Complex coding and professional work.",
        "gpt-6-sol" => "Legacy. Workhorse for everyday coding and agentic work.",
        "gpt-5.6-luna" => "Previous generation. Quick, routine work at low usage.",
        "gpt-5.6-terra" => "Previous generation. A balanced choice for everyday coding.",
        "gpt-5.6-sol" => "Previous generation. Architecture, hard debugging, and large refactors.",
        _ => "Choose based on the provider documentation.",
    }
}

fn effort_description(effort: ReasoningEffort) -> &'static str {
    match effort {
        ReasoningEffort::Low => "Fastest. Good for simple edits, questions, and routine tasks.",
        ReasoningEffort::Medium => "Balanced default. Recommended for everyday development.",
        ReasoningEffort::High => "More analysis for debugging and multi-file implementation.",
        ReasoningEffort::Xhigh => "Deep analysis for difficult, ambiguous, or high-risk work.",
        ReasoningEffort::Max => "Maximum depth for the hardest tasks; slowest and most expensive.",
        ReasoningEffort::Ultra => {
            "Maximum depth with automatic task delegation. Native Codex only."
        }
        ReasoningEffort::Persistent => {
            "Keeps working on long-running tasks for hours, past its first answer. Native Codex only."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn rendered(app: &PickerApp) -> String {
        let mut terminal = Terminal::new(TestBackend::new(96, 30)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn the_model_screen_shows_the_whole_catalog() {
        let app = PickerApp::new(
            ModelCatalog::built_in(),
            PickerRequest {
                model: "gpt-5.6-terra".into(),
                effort: ReasoningEffort::Medium,
                choose_model: true,
                choose_effort: true,
            },
        );
        let screen = rendered(&app);
        assert!(screen.contains("gpt-6.1-sol"), "GPT-6.1 Sol is missing");
        for model in ModelCatalog::built_in().models {
            let id = &model.id;
            assert!(
                screen.contains(id.as_str()),
                "{id} is missing from the picker"
            );
        }
    }

    /// The generic line is for a model that shipped after this release, and
    /// it reads as "alc knows nothing about this one" - which is wrong for a
    /// model alc ships.
    #[test]
    fn every_model_alc_ships_has_a_hint_of_its_own() {
        let generic = beginner_model_hint("a-model-released-tomorrow");
        for model in ModelCatalog::built_in().models {
            let id = &model.id;
            assert_ne!(beginner_model_hint(id), generic, "{id} has no hint");
        }
    }

    /// The picker calls exactly one model the starting point, and it is the
    /// one a session starts on when nothing names a model. Two places saying
    /// two different things is how the guide came to recommend a model the
    /// launch had already moved away from.
    #[test]
    fn the_model_called_the_starting_point_is_the_one_sessions_start_on() {
        let home = tempfile::tempdir().unwrap();
        let mut provider = crate::config::Provider::for_kind(crate::config::ProviderKind::Codex);
        provider.codex_home = Some(home.path().display().to_string());
        let starts_on = crate::launch::resolve_codex_model(&provider).unwrap();

        for model in ModelCatalog::built_in().models {
            let hint = beginner_model_hint(&model.id);
            assert_eq!(
                hint.contains("starting point"),
                model.id == starts_on,
                "{}: {hint}",
                model.id
            );
        }
    }

    #[test]
    fn the_starting_point_hint_moves_to_gpt_6_3_astra() {
        assert!(beginner_model_hint("gpt-6.3-astra").contains("starting point"));
        assert!(!beginner_model_hint("gpt-6.2-sol").contains("starting point"));
    }

    #[test]
    fn gpt_6_3_astra_is_the_pickers_starting_point_with_medium_effort() {
        let mut app = PickerApp::new(
            ModelCatalog::built_in(),
            PickerRequest {
                model: "gpt-6-sol".into(),
                effort: ReasoningEffort::Medium,
                choose_model: true,
                choose_effort: true,
            },
        );
        // Astra 6.3 heads the list, six rows above GPT-6 Sol.
        app.move_selected(-6);
        assert_eq!(app.selected_model().unwrap().id, "gpt-6.3-astra");
        assert!(rendered(&app).contains("starting point"));
        assert!(!beginner_model_hint("gpt-6-sol").contains("starting point"));
        app.advance();
        assert_eq!(app.effort, ReasoningEffort::Medium);
        let screen = rendered(&app);
        assert!(
            screen.contains("2. medium  [recommended]"),
            "GPT-6.3 Astra must recommend medium, its Codex default: {screen}"
        );
        assert!(!screen.contains("1. low  [recommended]"));
    }

    #[test]
    fn effort_recommendation_uses_the_catalog_default_not_the_saved_effort() {
        for (model, recommended) in [
            ("gpt-6.1-sol", "1. low  [recommended]"),
            ("gpt-6-astra", "2. medium  [recommended]"),
        ] {
            for choose_model in [true, false] {
                let mut app = PickerApp::new(
                    ModelCatalog::built_in(),
                    PickerRequest {
                        model: model.into(),
                        effort: ReasoningEffort::Max,
                        choose_model,
                        choose_effort: true,
                    },
                );
                if choose_model {
                    app.advance();
                }
                let screen = rendered(&app);
                assert!(
                    screen.contains(recommended),
                    "{model}, choose_model={choose_model}: {screen}"
                );
                assert_eq!(screen.matches("[recommended]").count(), 1);
                app.advance();
                assert_eq!(
                    app.take_result(),
                    Some(Some(RuntimeSelection {
                        model: model.into(),
                        effort: ReasoningEffort::Max,
                    }))
                );
            }
        }
    }

    #[test]
    fn an_unknown_fixed_model_keeps_the_generic_medium_recommendation() {
        let mut app = PickerApp::new(
            ModelCatalog::built_in(),
            PickerRequest {
                model: "unknown".into(),
                effort: ReasoningEffort::High,
                choose_model: false,
                choose_effort: true,
            },
        );
        let screen = rendered(&app);
        assert!(screen.contains("2. medium  [recommended]"));
        assert_eq!(screen.matches("[recommended]").count(), 1);
        app.advance();
        assert_eq!(
            app.take_result(),
            Some(Some(RuntimeSelection {
                model: "unknown".into(),
                effort: ReasoningEffort::High,
            }))
        );
    }

    /// The rows are the model's own efforts: `persistent` only where the
    /// catalog lists it, and no `ultra` on a Luna, which would only be
    /// refused once the session started.
    #[test]
    fn the_effort_screen_shows_the_models_own_levels() {
        for model in ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6-luna"] {
            let catalog = ModelCatalog::built_in();
            let supported = catalog.find(model).unwrap().supported_efforts.clone();
            let mut app = PickerApp::new(
                catalog,
                PickerRequest {
                    model: model.into(),
                    effort: ReasoningEffort::Medium,
                    choose_model: true,
                    choose_effort: true,
                },
            );
            app.advance();
            let screen = rendered(&app);
            for effort in ReasoningEffort::ALL {
                assert_eq!(
                    screen.contains(&format!(". {effort}")),
                    supported.contains(&effort),
                    "{model}: {effort}: {screen}"
                );
            }
        }
    }

    #[test]
    fn persistent_is_offered_on_gpt_6_3_astra_and_selectable() {
        let mut app = PickerApp::new(
            ModelCatalog::built_in(),
            PickerRequest {
                model: "gpt-6.3-astra".into(),
                effort: ReasoningEffort::Medium,
                choose_model: false,
                choose_effort: true,
            },
        );
        // low, medium, high, xhigh, max, ultra, persistent.
        app.select_index(6);
        assert!(rendered(&app).contains("long-running"));
        app.advance();
        assert_eq!(
            app.take_result(),
            Some(Some(RuntimeSelection {
                model: "gpt-6.3-astra".into(),
                effort: ReasoningEffort::Persistent,
            }))
        );
    }

    /// A saved `persistent` carried over to a model without it lands on that
    /// model's own default instead of being returned unseen.
    #[test]
    fn an_effort_the_model_does_not_serve_settles_on_its_default() {
        let mut app = PickerApp::new(
            ModelCatalog::built_in(),
            PickerRequest {
                model: "gpt-6-luna".into(),
                effort: ReasoningEffort::Persistent,
                choose_model: false,
                choose_effort: true,
            },
        );
        app.advance();
        assert_eq!(
            app.take_result(),
            Some(Some(RuntimeSelection {
                model: "gpt-6-luna".into(),
                effort: ReasoningEffort::Medium,
            }))
        );
    }

    /// An unknown model lands on the head of the catalog rather than on a
    /// slug the picker has memorised, so the fallback follows the catalog
    /// wherever it goes instead of needing its own release to keep up.
    #[test]
    fn picker_defaults_to_the_head_of_the_catalog_when_model_is_unknown() {
        let catalog = ModelCatalog::built_in();
        let head = catalog.models[0].id.clone();
        let app = PickerApp::new(
            catalog,
            PickerRequest {
                model: "unknown".into(),
                effort: ReasoningEffort::Medium,
                choose_model: true,
                choose_effort: true,
            },
        );
        assert_eq!(app.selected_model().unwrap().id, head);
    }

    #[test]
    fn the_top_tier_is_the_last_one_offered() {
        assert_eq!(
            ReasoningEffort::ALL.last(),
            Some(&ReasoningEffort::Persistent)
        );
        assert!(effort_description(ReasoningEffort::Max).contains("Maximum"));
    }

    /// `ultra` is reachable natively but not through the bundled bridge, so
    /// its description has to say which, or a user picking it in the TUI
    /// would be choosing something that silently becomes `max`.
    #[test]
    fn the_ultra_tier_says_where_it_works() {
        for effort in [ReasoningEffort::Ultra, ReasoningEffort::Persistent] {
            let described = effort_description(effort);
            assert!(described.contains("Native Codex only"), "{described}");
        }
    }

    #[test]
    fn saved_effort_is_preserved_for_the_current_model() {
        let catalog = ModelCatalog::built_in();
        let mut app = PickerApp::new(
            catalog,
            PickerRequest {
                model: "gpt-6-sol".into(),
                effort: ReasoningEffort::Max,
                choose_model: true,
                choose_effort: true,
            },
        );
        app.advance();
        assert_eq!(app.effort, ReasoningEffort::Max);
    }

    #[test]
    fn changing_model_selects_its_codex_default_effort() {
        let catalog = ModelCatalog::built_in();
        let mut app = PickerApp::new(
            catalog,
            PickerRequest {
                model: "gpt-6-astra".into(),
                effort: ReasoningEffort::Medium,
                choose_model: true,
                choose_effort: true,
            },
        );
        app.move_selected(-1);
        app.advance();
        assert_eq!(
            app.selected_model().unwrap().id,
            "gpt-6.1-sol",
            "the catalog lists the most capable model first"
        );
        assert_eq!(app.effort, ReasoningEffort::Low);
    }
}
