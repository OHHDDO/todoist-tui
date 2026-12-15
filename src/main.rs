mod api;
mod filter;
mod model;
mod xp;

use anyhow::{Context, Result};
use api::Todoist;
use chrono::{Local, NaiveDate};
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyModifiers},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use filter::Filter;
use model::{Due, Project, Section, Task};
use ratatui::{prelude::*, widgets::*};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    env, fs, io,
    path::PathBuf,
    sync::mpsc,
    time::Duration,
};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
enum ViewStyle {
    #[default]
    Table,
    Board,
    // Kept so older settings files that selected List still load.
    List,
}

impl ViewStyle {
    fn next(self) -> Self {
        match self {
            Self::Table => Self::Board,
            Self::Board | Self::List => Self::Table,
        }
    }
    fn previous(self) -> Self {
        match self {
            Self::Table | Self::List => Self::Board,
            Self::Board => Self::Table,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
enum Language {
    #[default]
    Auto,
    English,
    French,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
enum SortOrder {
    #[default]
    Todoist,
    DueDate,
    Priority,
    Name,
}

impl SortOrder {
    fn next(self) -> Self {
        match self {
            Self::Todoist => Self::DueDate,
            Self::DueDate => Self::Priority,
            Self::Priority => Self::Name,
            Self::Name => Self::Todoist,
        }
    }
    fn label(self, french: bool) -> &'static str {
        match self {
            Self::Todoist => tr(french, "Todoist", "Todoist"),
            Self::DueDate => tr(french, "due date", "échéance"),
            Self::Priority => tr(french, "priority", "priorité"),
            Self::Name => tr(french, "name", "nom"),
        }
    }
}

fn compare_tasks(left: &Task, right: &Task, sort: SortOrder) -> std::cmp::Ordering {
    match sort {
        SortOrder::Todoist => std::cmp::Ordering::Equal,
        SortOrder::DueDate => {
            let left = left.due.as_ref().map(|due| &due.date);
            let right = right.due.as_ref().map(|due| &due.date);
            match (left, right) {
                (Some(a), Some(b)) => a.cmp(b),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            }
        }
        SortOrder::Priority => right.priority.cmp(&left.priority),
        SortOrder::Name => left
            .content
            .to_lowercase()
            .cmp(&right.content.to_lowercase()),
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct SavedFilter {
    name: String,
    expression: String,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Settings {
    default_project_id: Option<String>,
    #[serde(default)]
    default_filter: Option<String>,
    #[serde(default)]
    view: ViewStyle,
    #[serde(default)]
    language: Language,
    #[serde(default)]
    sort: SortOrder,
    #[serde(default)]
    secondary_sort: Option<SortOrder>,
    #[serde(default = "default_board_columns")]
    board_columns: f32,
    #[serde(default = "default_daily_goal")]
    daily_goal: usize,
    #[serde(default)]
    saved_filters: Vec<SavedFilter>,
}

fn default_board_columns() -> f32 {
    3.0
}

fn default_daily_goal() -> usize {
    5
}

fn settings_path() -> PathBuf {
    env::var_os("TODOIST_TUI_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(".todoist-tui.json"))
}

fn cache_path() -> PathBuf {
    if let Some(path) = env::var_os("TODOIST_TUI_CACHE") {
        return PathBuf::from(path);
    }
    let cache_root = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")));
    cache_root
        .map(|root| root.join("todoist-tui").join("tasks.json"))
        .unwrap_or_else(|| PathBuf::from(".todoist-tui-cache.json"))
}

#[derive(Serialize, Deserialize, Default)]
struct CachedData {
    #[serde(default)]
    tasks: Vec<Task>,
    #[serde(default)]
    projects: Vec<Project>,
    #[serde(default)]
    sections: Vec<Section>,
    #[serde(default)]
    completions: HashMap<NaiveDate, usize>,
    #[serde(default)]
    completion_priorities: HashMap<NaiveDate, Vec<u8>>,
}

fn is_french() -> bool {
    let locale = env::var("TODOIST_TUI_LANG")
        .or_else(|_| env::var("LANG"))
        .unwrap_or_default();
    locale.to_lowercase().starts_with("fr")
}

fn tr(french: bool, en: &'static str, fr: &'static str) -> &'static str {
    if french { fr } else { en }
}

struct App {
    api: Todoist,
    offline: bool,
    tasks: Vec<Task>,
    projects: Vec<Project>,
    sections: Vec<Section>,
    completions: HashMap<NaiveDate, usize>,
    completion_priorities: HashMap<NaiveDate, Vec<u8>>,
    selected_project: String,
    default_project: Option<String>,
    default_filter: Option<String>,
    view: ViewStyle,
    language: Language,
    french: bool,
    settings_open: bool,
    settings_cursor: usize,
    original_settings: Settings,
    original_selected_project: String,
    board_scroll: usize,
    board_focus: Option<String>,
    board_vertical_offsets: HashMap<String, usize>,
    sort: SortOrder,
    secondary_sort: Option<SortOrder>,
    board_columns: f32,
    daily_goal: usize,
    saved_filters: Vec<SavedFilter>,
    filter_picker_open: bool,
    filter_picker_index: usize,
    shortcuts_open: bool,
    selected: usize,
    table_state: TableState,
    filter_text: String,
    filter: Filter,
    status: String,
    prompt: Option<Prompt>,
    pending_completions: HashSet<String>,
    undo_pending: bool,
    undo_in_flight: bool,
    undo_tx: mpsc::Sender<(Option<Task>, Result<(), String>)>,
    undo_rx: mpsc::Receiver<(Option<Task>, Result<(), String>)>,
    pending_subtasks: HashSet<String>,
    pending_deletions: HashSet<String>,
    completion_tx: mpsc::Sender<(String, Result<(), String>)>,
    completion_rx: mpsc::Receiver<(String, Result<(), String>)>,
    subtask_tx: mpsc::Sender<(String, Result<Task, String>)>,
    subtask_rx: mpsc::Receiver<(String, Result<Task, String>)>,
    create_tx: mpsc::Sender<(String, Result<Task, String>)>,
    create_rx: mpsc::Receiver<(String, Result<Task, String>)>,
    pending_creations: HashSet<String>,
    should_quit: bool,
}
struct Prompt {
    title: String,
    fields: Vec<(String, String)>,
    index: usize,
    editing: Option<String>,
    cursor: usize,
}

impl App {
    fn begin_undo_latest(&mut self) {
        self.undo_in_flight = true;
        let api = self.api.clone();
        let tx = self.undo_tx.clone();
        std::thread::spawn(move || {
            let result = api
                .latest_completed_task()
                .map_err(|error| error.to_string());
            match result {
                Ok(Some(task)) => {
                    let result = api.reopen(&task.id).map_err(|error| error.to_string());
                    let _ = tx.send((Some(task), result));
                }
                Ok(None) => {
                    let _ = tx.send((None, Ok(())));
                }
                Err(error) => {
                    let _ = tx.send((None, Err(error)));
                }
            }
        });
    }

    fn select_top_left(&mut self) {
        self.board_scroll = 0;
        self.board_vertical_offsets.clear();
        let visible = self.visible();
        if matches!(self.view, ViewStyle::Board) {
            let mut columns = self
                .sections
                .iter()
                .filter(|section| section.project_id == self.selected_project)
                .map(|section| Some(section.id.as_str()))
                .collect::<Vec<_>>();
            if self
                .tasks
                .iter()
                .any(|task| task.project_id == self.selected_project && task.section_id.is_none())
                || columns.is_empty()
            {
                columns.insert(0, None);
            }
            self.board_focus = columns
                .first()
                .and_then(|column| column.map(str::to_string));
            for column in columns {
                if let Some(first) = board_column_task_order(self, &visible, column).first() {
                    self.selected = visible.iter().position(|index| index == first).unwrap_or(0);
                    return;
                }
            }
        }
        self.selected = 0;
    }

    fn visible(&self) -> Vec<usize> {
        let mut indexes = self
            .tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                t.project_id == self.selected_project
                    && (self.pending_creations.contains(&t.id)
                        || self.filter.matches(t, &self.projects))
            })
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        let compare = |a: &usize, b: &usize| {
            compare_tasks(&self.tasks[*a], &self.tasks[*b], self.sort)
                .then_with(|| {
                    self.secondary_sort
                        .map(|sort| compare_tasks(&self.tasks[*a], &self.tasks[*b], sort))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.cmp(b))
        };
        if matches!(self.view, ViewStyle::Table | ViewStyle::List) {
            // A matching descendant keeps its ancestors visible so the list
            // always communicates which task it belongs to.
            let mut included = indexes.iter().copied().collect::<HashSet<_>>();
            let mut pending = indexes.clone();
            while let Some(index) = pending.pop() {
                if let Some(parent_id) = self.tasks[index].parent_id.as_deref()
                    && let Some(parent) = self.tasks.iter().position(|task| task.id == parent_id)
                    && self.tasks[parent].project_id == self.selected_project
                    && included.insert(parent)
                {
                    pending.push(parent);
                }
            }
            indexes = included.into_iter().collect();
            let mut children = HashMap::<Option<String>, Vec<usize>>::new();
            for &index in &indexes {
                let parent = self.tasks[index]
                    .parent_id
                    .as_ref()
                    .filter(|id| {
                        indexes
                            .iter()
                            .any(|candidate| self.tasks[*candidate].id == **id)
                    })
                    .cloned();
                children.entry(parent).or_default().push(index);
            }
            for siblings in children.values_mut() {
                siblings.sort_by(&compare);
            }
            fn append_tree(
                parent: Option<String>,
                children: &HashMap<Option<String>, Vec<usize>>,
                tasks: &[Task],
                output: &mut Vec<usize>,
            ) {
                if let Some(siblings) = children.get(&parent) {
                    for &index in siblings {
                        output.push(index);
                        append_tree(Some(tasks[index].id.clone()), children, tasks, output);
                    }
                }
            }
            let mut ordered = Vec::with_capacity(indexes.len());
            append_tree(None, &children, &self.tasks, &mut ordered);
            let root_section = |index: usize| {
                let mut task = &self.tasks[index];
                while let Some(parent_id) = task.parent_id.as_deref() {
                    if let Some(parent) = self
                        .tasks
                        .iter()
                        .find(|candidate| candidate.id == parent_id)
                    {
                        task = parent;
                    } else {
                        break;
                    }
                }
                task.section_id.clone()
            };
            let mut categories = vec![None];
            categories.extend(
                self.sections
                    .iter()
                    .filter(|section| section.project_id == self.selected_project)
                    .map(|section| Some(section.id.clone())),
            );
            for &index in &ordered {
                let category = root_section(index);
                if !categories.contains(&category) {
                    categories.push(category);
                }
            }
            let mut section_ordered = Vec::with_capacity(ordered.len());
            for category in categories {
                section_ordered.extend(
                    ordered
                        .iter()
                        .copied()
                        .filter(|index| root_section(*index) == category),
                );
            }
            return section_ordered;
        }
        indexes.sort_by(compare);
        indexes
    }
    fn refresh(&mut self) -> Result<()> {
        let live = (|| -> Result<_> {
            Ok((
                self.api.tasks()?,
                self.api.projects()?,
                self.api.sections()?,
                self.api.recent_completions()?,
            ))
        })();
        match live {
            Ok((tasks, projects, sections, completion_priorities)) => {
                self.tasks = tasks;
                self.projects = projects;
                self.sections = sections;
                self.completion_priorities = completion_priorities;
                self.completions = self
                    .completion_priorities
                    .iter()
                    .map(|(date, priorities)| (*date, priorities.len()))
                    .collect();
                self.offline = false;
                self.save_cache()?;
            }
            Err(sync_error) => {
                let cached = fs::read_to_string(cache_path())
                    .and_then(|data| Ok(serde_json::from_str::<CachedData>(&data)?));
                match cached {
                    Ok(cached) => {
                        self.tasks = cached.tasks;
                        self.projects = cached.projects;
                        self.sections = cached.sections;
                        self.completions = cached.completions;
                        self.completion_priorities = cached.completion_priorities;
                        self.offline = true;
                    }
                    Err(_) => {
                        return Err(
                            sync_error.context("Todoist is unavailable and no usable cache exists")
                        );
                    }
                }
            }
        }
        self.board_vertical_offsets.clear();
        if self.projects.iter().all(|p| p.id != self.selected_project) {
            self.selected_project = self
                .default_project
                .as_ref()
                .filter(|id| self.projects.iter().any(|p| &p.id == *id))
                .cloned()
                .or_else(|| {
                    self.projects
                        .iter()
                        .find(|p| p.inbox_project)
                        .map(|p| p.id.clone())
                })
                .or_else(|| self.projects.first().map(|p| p.id.clone()))
                .unwrap_or_default();
        }
        self.selected = self.selected.min(self.visible().len().saturating_sub(1));
        Ok(())
    }
    fn save_cache(&self) -> Result<()> {
        if let Some(parent) = cache_path().parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(
            cache_path(),
            serde_json::to_vec(&CachedData {
                tasks: self.tasks.clone(),
                projects: self.projects.clone(),
                sections: self.sections.clone(),
                completions: self.completions.clone(),
                completion_priorities: self.completion_priorities.clone(),
            })?,
        )?;
        Ok(())
    }
    fn project_name(&self) -> &str {
        self.projects
            .iter()
            .find(|p| p.id == self.selected_project)
            .map(|p| p.name.as_str())
            .unwrap_or(if self.french {
                "Boîte de réception"
            } else {
                "Inbox"
            })
    }
    fn save_settings(&self) -> Result<()> {
        let data = serde_json::to_string_pretty(&Settings {
            default_project_id: self.default_project.clone(),
            default_filter: self.default_filter.clone(),
            view: self.view,
            language: self.language,
            sort: self.sort,
            secondary_sort: self.secondary_sort,
            board_columns: self.board_columns,
            daily_goal: self.daily_goal,
            saved_filters: self.saved_filters.clone(),
        })?;
        fs::write(settings_path(), data)?;
        Ok(())
    }
    fn settings(&self) -> Settings {
        Settings {
            default_project_id: self.default_project.clone(),
            default_filter: self.default_filter.clone(),
            view: self.view,
            language: self.language,
            sort: self.sort,
            secondary_sort: self.secondary_sort,
            board_columns: self.board_columns,
            daily_goal: self.daily_goal,
            saved_filters: self.saved_filters.clone(),
        }
    }
    fn built_in_filters(&self) -> Vec<SavedFilter> {
        vec![
            SavedFilter {
                name: tr(self.french, "All tasks", "Toutes les tâches").into(),
                expression: String::new(),
            },
            SavedFilter {
                name: tr(self.french, "Due today", "Pour aujourd'hui").into(),
                expression: "due:today".into(),
            },
            SavedFilter {
                name: tr(self.french, "Due this week", "Cette semaine").into(),
                expression: "due:week".into(),
            },
            SavedFilter {
                name: tr(self.french, "Due within 7 days", "Dans les 7 jours").into(),
                expression: "due:within:7d".into(),
            },
            SavedFilter {
                name: tr(self.french, "Undated", "Sans échéance").into(),
                expression: "due:none".into(),
            },
            SavedFilter {
                name: tr(
                    self.french,
                    "This week + undated",
                    "Cette semaine + sans échéance",
                )
                .into(),
                expression: "due:week OR due:none".into(),
            },
            SavedFilter {
                name: tr(self.french, "Overdue", "En retard").into(),
                expression: "due:overdue".into(),
            },
        ]
    }
    fn open_filter_picker(&mut self) {
        let filters = self.built_in_filters();
        self.filter_picker_index = filters
            .iter()
            .chain(self.saved_filters.iter())
            .position(|filter| filter.expression == self.filter_text)
            .unwrap_or(0);
        self.filter_picker_open = true;
    }
    fn apply_filter(&mut self, filter: &SavedFilter) {
        match Filter::parse(&filter.expression) {
            Ok(parsed) => {
                self.filter = parsed;
                self.filter_text = filter.expression.clone();
                self.selected = 0;
                self.board_vertical_offsets.clear();
                self.filter_picker_open = false;
                self.status = format!("{}: {}", tr(self.french, "Filter", "Filtre"), filter.name);
            }
            Err(error) => {
                self.status = format!(
                    "{}: {error}",
                    tr(self.french, "Invalid filter", "Filtre invalide")
                )
            }
        }
    }
    fn handle_filter_picker(&mut self, key: KeyEvent) {
        let filters = self.built_in_filters();
        let total = filters.len() + self.saved_filters.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('f') => self.filter_picker_open = false,
            KeyCode::Up | KeyCode::Char('k') => {
                self.filter_picker_index = self.filter_picker_index.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.filter_picker_index =
                    (self.filter_picker_index + 1).min(total.saturating_sub(1))
            }
            KeyCode::Enter => {
                if self.filter_picker_index < filters.len() {
                    self.apply_filter(&filters[self.filter_picker_index].clone());
                } else if let Some(filter) = self
                    .saved_filters
                    .get(self.filter_picker_index - filters.len())
                    .cloned()
                {
                    self.apply_filter(&filter);
                }
            }
            KeyCode::Char('c') => {
                self.filter_picker_open = false;
                self.prompt = Some(Prompt {
                    title: tr(self.french, "Custom filter", "Filtre personnalisé").into(),
                    fields: vec![(
                        tr(self.french, "Expression", "Expression").into(),
                        self.filter_text.clone(),
                    )],
                    index: 0,
                    editing: Some("__filter".into()),
                    cursor: self.filter_text.len(),
                });
            }
            KeyCode::Char('s') => {
                self.filter_picker_open = false;
                self.prompt = Some(Prompt {
                    title: tr(
                        self.french,
                        "Save current filter",
                        "Enregistrer le filtre actuel",
                    )
                    .into(),
                    fields: vec![(
                        tr(self.french, "Filter name", "Nom du filtre").into(),
                        String::new(),
                    )],
                    index: 0,
                    editing: Some("__save_filter".into()),
                    cursor: 0,
                });
            }
            KeyCode::Char('d') => {
                if self.filter_picker_index >= filters.len() {
                    let index = self.filter_picker_index - filters.len();
                    if index < self.saved_filters.len() {
                        let removed = self.saved_filters.remove(index);
                        if removed.expression == self.filter_text {
                            self.filter = Filter::parse("").unwrap();
                            self.filter_text.clear();
                            self.selected = 0;
                        }
                        self.filter_picker_index =
                            self.filter_picker_index.min(total.saturating_sub(2));
                        if let Err(error) = self.save_settings() {
                            self.status = format!(
                                "{}: {error}",
                                tr(
                                    self.french,
                                    "Could not save settings",
                                    "Impossible d'enregistrer les réglages"
                                )
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }
    fn update_language(&mut self) {
        self.french = match self.language {
            Language::Auto => is_french(),
            Language::French => true,
            Language::English => false,
        };
    }
    fn open_settings(&mut self) {
        self.original_settings = self.settings();
        self.original_selected_project = self.selected_project.clone();
        self.settings_cursor = 0;
        self.settings_open = true;
    }
    fn cycle_setting(&mut self, direction: isize) {
        match self.settings_cursor {
            0 => {
                self.language = match (self.language, direction.signum()) {
                    (Language::Auto, 1) => Language::French,
                    (Language::French, 1) => Language::English,
                    (Language::English, 1) => Language::Auto,
                    (Language::Auto, -1) => Language::English,
                    (Language::English, -1) => Language::French,
                    (Language::French, -1) => Language::Auto,
                    (other, _) => other,
                };
                self.update_language();
            }
            1 => {
                self.cycle_project(direction);
                self.default_project = Some(self.selected_project.clone());
            }
            2 => {
                self.view = if direction >= 0 {
                    self.view.next()
                } else {
                    self.view.previous()
                };
            }
            3 => {
                let choices = self
                    .built_in_filters()
                    .into_iter()
                    .chain(self.saved_filters.iter().cloned())
                    .collect::<Vec<_>>();
                if !choices.is_empty() {
                    let current = self.default_filter.as_deref().unwrap_or("");
                    let index = choices
                        .iter()
                        .position(|filter| filter.expression == current)
                        .unwrap_or(0);
                    let next = (index as isize + direction.signum())
                        .rem_euclid(choices.len() as isize) as usize;
                    self.default_filter = Some(choices[next].expression.clone());
                }
            }
            4 => {
                self.board_columns =
                    (self.board_columns + direction.signum() as f32 * 0.5).clamp(1.0, 8.0);
            }
            5 => {
                self.daily_goal =
                    (self.daily_goal as isize + direction.signum()).clamp(1, 100) as usize;
            }
            _ => {}
        }
    }
    fn handle_settings(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.default_project = self.original_settings.default_project_id.clone();
                self.view = self.original_settings.view;
                self.language = self.original_settings.language;
                self.default_filter = self.original_settings.default_filter.clone();
                self.board_columns = self.original_settings.board_columns;
                self.daily_goal = self.original_settings.daily_goal;
                self.update_language();
                self.selected_project = self.original_selected_project.clone();
                self.settings_open = false;
                self.status = tr(self.french, "Changes discarded", "Modifications annulées").into();
            }
            KeyCode::Tab => self.commit_settings(),
            KeyCode::Up | KeyCode::Char('k') => {
                self.settings_cursor = self.settings_cursor.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.settings_cursor = (self.settings_cursor + 1).min(6)
            }
            KeyCode::Left
                if self.settings_cursor == 4 && key.modifiers.contains(KeyModifiers::SHIFT) =>
            {
                self.board_columns = (self.board_columns - 1.0).max(1.0);
            }
            KeyCode::Right
                if self.settings_cursor == 4 && key.modifiers.contains(KeyModifiers::SHIFT) =>
            {
                self.board_columns = (self.board_columns + 1.0).min(8.0);
            }
            KeyCode::Left | KeyCode::Char('h') => self.cycle_setting(-1),
            KeyCode::Right | KeyCode::Char('l') => self.cycle_setting(1),
            KeyCode::Enter => {
                if self.settings_cursor == 6 {
                    self.commit_settings();
                } else {
                    self.cycle_setting(1);
                }
            }
            _ => {}
        }
    }
    fn commit_settings(&mut self) {
        match self.save_settings() {
            Ok(()) => {
                self.original_settings = self.settings();
                self.settings_open = false;
                self.status = tr(self.french, "Settings saved", "Réglages enregistrés").into();
            }
            Err(e) => {
                self.status = format!(
                    "{}: {e}",
                    tr(
                        self.french,
                        "Could not save settings",
                        "Impossible d'enregistrer les réglages"
                    )
                )
            }
        }
    }
    fn cycle_project(&mut self, direction: isize) {
        if self.projects.is_empty() {
            return;
        }
        let current = self
            .projects
            .iter()
            .position(|p| p.id == self.selected_project)
            .unwrap_or(0);
        let n = self.projects.len() as isize;
        let next = (current as isize + direction).rem_euclid(n) as usize;
        self.selected_project = self.projects[next].id.clone();
        self.selected = 0;
        self.board_focus = None;
        self.board_scroll = 0;
        self.board_vertical_offsets.clear();
    }
    fn move_board_column(&mut self, right: bool) {
        let mut columns = self
            .sections
            .iter()
            .filter(|s| s.project_id == self.selected_project)
            .map(|s| Some(s.id.as_str()))
            .collect::<Vec<_>>();
        if self
            .tasks
            .iter()
            .any(|t| t.project_id == self.selected_project && t.section_id.is_none())
            || columns.is_empty()
        {
            columns.insert(0, None);
        }
        if columns.is_empty() {
            return;
        }

        let visible = self.visible();
        let current_task = visible.get(self.selected).copied();
        let current_column = self
            .board_focus
            .as_deref()
            .and_then(|id| columns.iter().position(|column| *column == Some(id)))
            .or_else(|| {
                current_task.map(|task_index| {
                    columns
                        .iter()
                        .position(|id| *id == self.tasks[task_index].section_id.as_deref())
                        .unwrap_or(0)
                })
            })
            .unwrap_or_else(|| self.board_scroll.min(columns.len() - 1));
        let target_column = if right {
            (current_column + 1).min(columns.len() - 1)
        } else {
            current_column.saturating_sub(1)
        };
        let current_order = board_column_task_order(self, &visible, columns[current_column]);
        let current_row = current_task
            .and_then(|task| current_order.iter().position(|i| *i == task))
            .unwrap_or(0);
        let destination = board_column_task_order(self, &visible, columns[target_column]);
        self.board_focus = columns[target_column].map(str::to_string);
        if let Some(target) = destination.get(current_row.min(destination.len().saturating_sub(1)))
        {
            self.selected = visible
                .iter()
                .position(|index| *index == *target)
                .unwrap_or(self.selected);
        }

        let max_scroll = columns
            .len()
            .saturating_sub(self.board_columns.ceil() as usize);
        let left_column = self.board_scroll;
        if target_column < left_column {
            self.board_scroll = target_column.min(max_scroll);
        } else if target_column as f32 >= left_column as f32 + self.board_columns {
            self.board_scroll = target_column
                .saturating_sub(self.board_columns.floor() as usize - 1)
                .min(max_scroll);
        }
        self.ensure_board_selection_visible();
    }
    fn move_board_task(&mut self, down: bool) {
        let visible = self.visible();
        let Some(task_index) = visible.get(self.selected).copied() else {
            return;
        };
        let section = self.tasks[task_index].section_id.as_deref();
        if self.board_focus.as_deref() != section {
            return;
        }
        let in_column = board_column_task_order(self, &visible, section);
        let position = in_column.iter().position(|index| *index == task_index);
        let Some(position) = position else {
            return;
        };
        let target = if down {
            (position + 1).min(in_column.len().saturating_sub(1))
        } else {
            position.saturating_sub(1)
        };
        self.selected = visible
            .iter()
            .position(|index| *index == in_column[target])
            .unwrap_or(self.selected);
        self.board_focus = self.tasks[in_column[target]].section_id.clone();
        self.ensure_board_selection_visible();
    }
    fn ensure_board_selection_visible(&mut self) {
        let visible = self.visible();
        let Some(task_index) = visible.get(self.selected).copied() else {
            return;
        };
        if self.board_focus.as_deref() != self.tasks[task_index].section_id.as_deref() {
            return;
        }
        let mut root_index = task_index;
        let mut ancestors = HashSet::new();
        while let Some(parent_id) = self.tasks[root_index].parent_id.as_deref() {
            if !ancestors.insert(parent_id.to_string()) {
                break;
            }
            let Some(parent) = visible
                .iter()
                .copied()
                .find(|index| self.tasks[*index].id == parent_id)
            else {
                break;
            };
            root_index = parent;
        }
        let section = self.tasks[root_index].section_id.as_deref();
        let groups = board_groups(self, &visible, section);
        let Some(target_group) = groups.iter().position(|(parent, _)| *parent == root_index) else {
            return;
        };
        let selected_line = board_group_selected_line_offset(self, &groups[target_group]);
        let key = board_column_key(section);
        let (terminal_width, terminal_rows) = crossterm::terminal::size().unwrap_or((120, 40));
        let (board_width, inner_height) =
            board_dimensions(self, terminal_width, terminal_rows.saturating_sub(8));
        let mut offset = *self.board_vertical_offsets.get(&key).unwrap_or(&0);
        if target_group < offset {
            offset = target_group;
        }
        while target_group >= offset
            && !board_group_is_visible(
                self,
                &groups,
                offset,
                target_group,
                selected_line,
                board_width,
                inner_height,
            )
            && offset < target_group
        {
            offset += 1;
        }
        self.board_vertical_offsets.insert(key, offset);
    }
    fn xp_summary(&self) -> xp::Summary {
        xp::summarize(
            &self.completions,
            &self.completion_priorities,
            Local::now().date_naive(),
        )
    }
    fn start_create(&mut self) {
        let current_section = self
            .board_focus
            .as_deref()
            .and_then(|id| self.sections.iter().find(|section| section.id == id))
            .map(|section| section.name.clone())
            .or_else(|| {
                self.visible()
                    .get(self.selected)
                    .and_then(|index| self.tasks[*index].section_id.as_deref())
                    .and_then(|id| self.sections.iter().find(|section| section.id == id))
                    .map(|section| section.name.clone())
            })
            .unwrap_or_default();
        self.prompt = Some(Prompt {
            title: tr(self.french, "Quick add task", "Ajout rapide").into(),
            fields: vec![
                (tr(self.french, "Task", "Tâche").into(), String::new()),
                (
                    tr(
                        self.french,
                        "Subcategory (blank for none)",
                        "Sous-catégorie (vide = aucune)",
                    )
                    .into(),
                    current_section,
                ),
            ],
            index: 0,
            editing: Some("__quick_add".into()),
            cursor: 0,
        });
    }
    fn start_create_subtask(&mut self) {
        let Some(task_index) = self.visible().get(self.selected).copied() else {
            self.status = tr(
                self.french,
                "Select a parent task first",
                "Sélectionnez d'abord une tâche parente",
            )
            .into();
            return;
        };
        let selected_task = &self.tasks[task_index];
        let parent_id = if self.pending_subtasks.contains(&selected_task.id) {
            selected_task
                .parent_id
                .clone()
                .unwrap_or_else(|| selected_task.id.clone())
        } else {
            selected_task.id.clone()
        };
        let parent = self
            .tasks
            .iter()
            .find(|task| task.id == parent_id)
            .map(|task| task.content.clone())
            .unwrap_or_else(|| selected_task.content.clone());
        self.prompt = Some(Prompt {
            title: format!(
                "{} · {parent}",
                tr(self.french, "New subtask", "Nouvelle sous-tâche")
            ),
            fields: vec![(
                tr(self.french, "Subtask", "Sous-tâche").into(),
                String::new(),
            )],
            index: 0,
            editing: Some(format!("__subtask:{parent_id}")),
            cursor: 0,
        });
    }
    fn start_edit(&mut self) {
        let Some(i) = self.visible().get(self.selected).copied() else {
            self.status = tr(self.french, "No task selected", "Aucune tâche sélectionnée").into();
            return;
        };
        let t = &self.tasks[i];
        self.prompt = Some(Prompt {
            title: tr(self.french, "Edit task", "Modifier la tâche").into(),
            fields: vec![
                (tr(self.french, "Task", "Tâche").into(), t.content.clone()),
                (
                    tr(
                        self.french,
                        "Due date (blank for none)",
                        "Échéance (vide = aucune)",
                    )
                    .into(),
                    t.due.as_ref().map(|d| d.string.clone()).unwrap_or_default(),
                ),
                (
                    tr(self.french, "Priority 1-4", "Priorité 1-4").into(),
                    (5u8.saturating_sub(t.priority)).to_string(),
                ),
                (
                    tr(
                        self.french,
                        "Labels (comma separated)",
                        "Étiquettes (séparées par des virgules)",
                    )
                    .into(),
                    t.labels.join(","),
                ),
                (
                    tr(self.french, "Description", "Description").into(),
                    t.description.clone(),
                ),
                (
                    tr(
                        self.french,
                        "Category (blank for none)",
                        "Catégorie (vide = aucune)",
                    )
                    .into(),
                    t.section_id
                        .as_deref()
                        .and_then(|id| self.sections.iter().find(|section| section.id == id))
                        .map(|section| section.name.clone())
                        .unwrap_or_default(),
                ),
            ],
            index: 0,
            editing: Some(t.id.clone()),
            cursor: t.content.len(),
        });
    }
    fn prompt_key(&mut self, key: KeyEvent) {
        let Some(p) = self.prompt.as_mut() else {
            return;
        };
        // Cursor offsets are byte offsets. Clamp them whenever navigation
        // changes the active field so typing into a shorter field cannot panic.
        let active = &p.fields[p.index].1;
        p.cursor = p.cursor.min(active.len());
        while !active.is_char_boundary(p.cursor) {
            p.cursor -= 1;
        }
        let is_new_task = p.editing.as_deref() == Some("__quick_add");
        // Many terminals encode Ctrl+Enter as Ctrl+J (line feed), while some
        // report it as Enter with the control modifier. Accept both forms.
        let submit = is_new_task
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && (key.code == KeyCode::Enter
                || matches!(key.code, KeyCode::Char('j' | 'J' | 'm' | 'M')));
        if submit {
            p.index = p.fields.len() - 1;
            p.cursor = p.fields[p.index].1.len();
        }
        match if submit { KeyCode::Enter } else { key.code } {
            KeyCode::Esc => {
                self.prompt = None;
                self.status = tr(self.french, "Cancelled", "Annulé").into();
            }
            KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::CONTROL) && c == 'u' => {
                p.fields[p.index].1.clear();
                p.cursor = 0;
            }
            KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => p.cursor = 0,
            KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                p.cursor = p.fields[p.index].1.len()
            }
            KeyCode::Left => {
                let text = &p.fields[p.index].1;
                p.cursor = text[..p.cursor].char_indices().last().map_or(0, |(i, _)| i);
            }
            KeyCode::Right => {
                let text = &p.fields[p.index].1;
                p.cursor += text[p.cursor..].chars().next().map_or(0, char::len_utf8);
            }
            KeyCode::Home => p.cursor = 0,
            KeyCode::End => p.cursor = p.fields[p.index].1.len(),
            KeyCode::Up if p.fields.len() > 1 => {
                p.index = p.index.saturating_sub(1);
                p.cursor = p.fields[p.index].1.len();
            }
            KeyCode::Down if p.fields.len() > 1 => {
                p.index = (p.index + 1).min(p.fields.len() - 1);
                p.cursor = p.fields[p.index].1.len();
            }
            KeyCode::Tab if p.fields.len() > 1 => {
                p.index = (p.index + 1) % p.fields.len();
                p.cursor = p.fields[p.index].1.len();
            }
            KeyCode::Char(c) => {
                p.fields[p.index].1.insert(p.cursor, c);
                p.cursor += c.len_utf8();
            }
            KeyCode::Backspace => {
                if p.cursor > 0 {
                    let start = p.fields[p.index].1[..p.cursor]
                        .char_indices()
                        .last()
                        .map_or(0, |(i, _)| i);
                    p.fields[p.index].1.drain(start..p.cursor);
                    p.cursor = start;
                }
            }
            KeyCode::Delete => {
                let text = &mut p.fields[p.index].1;
                if p.cursor < text.len() {
                    let end = p.cursor + text[p.cursor..].chars().next().map_or(0, char::len_utf8);
                    text.drain(p.cursor..end);
                }
            }
            KeyCode::Enter => {
                if !submit
                    && p.fields.len() > 1
                    && p.editing.as_deref() != Some("__filter")
                    && p.editing.as_deref() != Some("__save_filter")
                {
                    p.index = p.fields.len() - 1;
                    p.cursor = p.fields[p.index].1.len();
                }
                if p.index + 1 < p.fields.len() {
                    p.index += 1;
                    p.cursor = p.fields[p.index].1.len();
                    return;
                }
                let p = self.prompt.take().unwrap();
                let value = |n: usize| p.fields[n].1.trim().to_string();
                if p.editing.as_deref() == Some("__quick_add") {
                    let mut text = value(0);
                    if text.is_empty() {
                        self.status = tr(
                            self.french,
                            "Task cannot be empty",
                            "La tâche ne peut pas être vide",
                        )
                        .into();
                        return;
                    }
                    let current_project = self
                        .projects
                        .iter()
                        .find(|project| project.id == self.selected_project)
                        .cloned();
                    let has_project = text.split_whitespace().any(|token| token.starts_with('#'));
                    let has_section = text.split_whitespace().any(|token| token.starts_with('/'));
                    let chosen_section = value(1);
                    if !has_project {
                        if let Some(project) = current_project.as_ref().filter(|p| !p.inbox_project)
                        {
                            let escaped = project.name.replace(' ', "\\ ");
                            text.push_str(" #");
                            text.push_str(&escaped);
                        }
                    }
                    if !has_section {
                        if !chosen_section.is_empty() {
                            text.push_str(" /");
                            text.push_str(&chosen_section.replace(' ', "\\ "));
                        }
                    }
                    let project_id = current_project
                        .as_ref()
                        .map(|project| project.id.clone())
                        .unwrap_or_else(|| self.selected_project.clone());
                    let pending_id = format!(
                        "__pending_create_{}",
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_nanos()
                    );
                    self.tasks.push(Task {
                        id: pending_id.clone(),
                        content: format!("{} · {}", value(0), tr(self.french, "adding…", "ajout…")),
                        description: String::new(),
                        project_id: project_id.clone(),
                        section_id: if has_section {
                            None
                        } else if chosen_section.is_empty() {
                            None
                        } else {
                            self.sections
                                .iter()
                                .find(|section| {
                                    section.project_id == project_id
                                        && section.name.eq_ignore_ascii_case(&chosen_section)
                                })
                                .map(|section| section.id.clone())
                        },
                        parent_id: None,
                        labels: Vec::new(),
                        priority: 1,
                        due: None,
                    });
                    self.pending_creations.insert(pending_id.clone());
                    let api = self.api.clone();
                    let tx = self.create_tx.clone();
                    std::thread::spawn(move || {
                        let result = api.quick_create(&text).map_err(|error| error.to_string());
                        let _ = tx.send((pending_id, result));
                    });
                    self.status = tr(self.french, "Adding task…", "Ajout de la tâche…").into();
                    return;
                }
                if p.editing.as_deref() == Some("__save_filter") {
                    let name = value(0);
                    if name.is_empty() {
                        self.status = tr(
                            self.french,
                            "Filter name cannot be empty",
                            "Le nom du filtre ne peut pas être vide",
                        )
                        .into();
                    } else {
                        let preset = SavedFilter {
                            name: name.clone(),
                            expression: self.filter_text.clone(),
                        };
                        if let Some(existing) = self
                            .saved_filters
                            .iter_mut()
                            .find(|filter| filter.name.eq_ignore_ascii_case(&name))
                        {
                            *existing = preset;
                        } else {
                            self.saved_filters.push(preset);
                        }
                        self.status = match self.save_settings() {
                            Ok(()) => format!(
                                "{}: {name}",
                                tr(self.french, "Saved filter", "Filtre enregistré")
                            ),
                            Err(error) => format!(
                                "{}: {error}",
                                tr(
                                    self.french,
                                    "Could not save settings",
                                    "Impossible d'enregistrer les réglages"
                                )
                            ),
                        };
                    }
                    return;
                }
                if let Some(parent_id) = p
                    .editing
                    .as_deref()
                    .and_then(|id| id.strip_prefix("__subtask:"))
                {
                    let parent = self.tasks.iter().find(|task| task.id == parent_id).cloned();
                    let Some(parent) = parent else {
                        return;
                    };
                    let pending_id = format!(
                        "__pending_subtask_{}",
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_nanos()
                    );
                    self.pending_subtasks.insert(pending_id.clone());
                    self.tasks.push(Task {
                        id: pending_id.clone(),
                        content: value(0),
                        description: String::new(),
                        project_id: parent.project_id.clone(),
                        section_id: parent.section_id.clone(),
                        parent_id: Some(parent.id.clone()),
                        labels: Vec::new(),
                        priority: 1,
                        due: None,
                    });
                    let api = self.api.clone();
                    let tx = self.subtask_tx.clone();
                    let content = self.tasks.last().unwrap().content.clone();
                    let language = if self.french { "fr" } else { "en" }.to_string();
                    std::thread::spawn(move || {
                        let result = api
                            .create(
                                &content,
                                "",
                                "",
                                &parent.project_id,
                                1,
                                "",
                                Some(&parent.id),
                                "",
                                parent.section_id.as_deref(),
                                None,
                                None,
                                &language,
                            )
                            .map_err(|error| error.to_string());
                        let _ = tx.send((pending_id, result));
                    });
                    self.status =
                        tr(self.french, "Adding subtask…", "Ajout de la sous-tâche…").into();
                    return;
                }
                let result = if let Some(id) = p.editing {
                    if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
                        let section_name = value(5);
                        let section = if section_name.is_empty() {
                            Some(None)
                        } else {
                            self.sections
                                .iter()
                                .find(|section| {
                                    section.project_id == t.project_id
                                        && section.name.eq_ignore_ascii_case(&section_name)
                                })
                                .map(|section| Some(section.id.clone()))
                        };
                        let Some(section) = section else {
                            self.status = tr(
                                self.french,
                                "Unknown category name",
                                "Nom de catégorie inconnu",
                            )
                            .into();
                            return;
                        };
                        t.content = value(0);
                        t.priority = 5u8.saturating_sub(value(2).parse().unwrap_or(1).clamp(1, 4));
                        t.labels = value(3)
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect();
                        t.description = value(4);
                        t.section_id = section;
                        if value(1).is_empty() {
                            t.due = None
                        } else {
                            let due_string = value(1);
                            if let Some(due) = t.due.as_mut() {
                                due.string = due_string;
                            } else {
                                // Undated tasks have no Due object to mutate.
                                t.due = Some(Due {
                                    date: String::new(),
                                    string: due_string,
                                    is_recurring: false,
                                });
                            }
                        }
                        self.api.update(t)
                    } else {
                        return;
                    }
                } else {
                    let project_name = value(3);
                    let project = if project_name.is_empty() {
                        Some(self.selected_project.clone())
                    } else {
                        self.projects
                            .iter()
                            .find(|x| x.name.eq_ignore_ascii_case(&project_name))
                            .map(|x| x.id.clone())
                    };
                    let Some(project) = project else {
                        self.status =
                            tr(self.french, "Unknown project name", "Nom de projet inconnu").into();
                        return;
                    };
                    let section = self
                        .sections
                        .iter()
                        .find(|s| s.project_id == project && s.name.eq_ignore_ascii_case(&value(4)))
                        .map(|s| s.id.as_str());
                    if !value(4).is_empty() && section.is_none() {
                        self.status = tr(
                            self.french,
                            "Unknown section name",
                            "Nom de section inconnu",
                        )
                        .into();
                        return;
                    }
                    let assignee = value(9);
                    self.api.create(
                        &value(0),
                        &value(7),
                        &value(1),
                        &project,
                        5u8.saturating_sub(value(5).parse().unwrap_or(1).clamp(1, 4)),
                        &value(6),
                        None,
                        &value(2),
                        section,
                        value(8).parse::<u64>().ok(),
                        if assignee.is_empty() {
                            None
                        } else {
                            Some(assignee.as_str())
                        },
                        if self.french { "fr" } else { "en" },
                    )
                };
                match result {
                    Ok(_) => {
                        if let Err(e) = self.refresh() {
                            self.status = format!(
                                "{}: {e}",
                                tr(
                                    self.french,
                                    "Saved, refresh failed",
                                    "Enregistré, actualisation impossible"
                                )
                            )
                        } else {
                            self.status = tr(self.french, "Task saved", "Tâche enregistrée").into()
                        }
                    }
                    Err(e) => {
                        self.status = format!(
                            "{}: {e}",
                            tr(self.french, "Todoist error", "Erreur Todoist")
                        )
                    }
                }
            }
            _ => {}
        }
    }
    fn handle(&mut self, key: KeyEvent) {
        if self.shortcuts_open {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('?')) {
                self.shortcuts_open = false;
            }
            return;
        }
        if self.filter_picker_open {
            self.handle_filter_picker(key);
            return;
        }
        if self.settings_open {
            self.handle_settings(key);
            return;
        }
        if self.prompt.is_some() {
            self.prompt_key(key);
            return;
        }
        let len = self.visible().len();
        match key.code {
            KeyCode::Char('?') => self.shortcuts_open = true,
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Tab | KeyCode::Char('s') => self.open_settings(),
            KeyCode::Char('[') => self.cycle_project(-1),
            KeyCode::Char(']') => self.cycle_project(1),
            KeyCode::Left if matches!(self.view, ViewStyle::Board) => self.move_board_column(false),
            KeyCode::Right if matches!(self.view, ViewStyle::Board) => self.move_board_column(true),
            KeyCode::Char('h') if matches!(self.view, ViewStyle::Board) => {
                self.move_board_column(false)
            }
            KeyCode::Char('l') if matches!(self.view, ViewStyle::Board) => {
                self.move_board_column(true)
            }
            KeyCode::Char('h') => self.cycle_project(-1),
            KeyCode::Char('l') => self.cycle_project(1),
            KeyCode::Char('P') => {
                self.default_project = Some(self.selected_project.clone());
                self.status = match self.save_settings() {
                    Ok(()) => format!(
                        "{}: {}",
                        tr(self.french, "Default project", "Projet par défaut"),
                        self.project_name()
                    ),
                    Err(e) => format!(
                        "{}: {e}",
                        tr(
                            self.french,
                            "Could not save settings",
                            "Impossible d'enregistrer les réglages"
                        )
                    ),
                };
            }
            KeyCode::Char('v') => {
                self.view = self.view.next();
                self.board_scroll = 0;
                let label = match self.view {
                    ViewStyle::Table => tr(self.french, "Table", "Tableau"),
                    ViewStyle::Board => tr(self.french, "Board", "Colonnes"),
                    ViewStyle::List => tr(self.french, "Table", "Tableau"),
                };
                self.status = format!("{}: {label}", tr(self.french, "View", "Affichage"));
                if let Err(e) = self.save_settings() {
                    self.status = format!(
                        "{}: {e}",
                        tr(
                            self.french,
                            "Could not save settings",
                            "Impossible d'enregistrer les réglages"
                        )
                    );
                }
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if matches!(self.view, ViewStyle::Board) {
                    self.move_board_task(true);
                } else {
                    self.selected = (self.selected + 1).min(len.saturating_sub(1));
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if matches!(self.view, ViewStyle::Board) {
                    self.move_board_task(false);
                } else {
                    self.selected = self.selected.saturating_sub(1);
                }
            }
            KeyCode::Char('n') => self.start_create(),
            KeyCode::Char('a') => self.start_create_subtask(),
            KeyCode::Char('e') => self.start_edit(),
            KeyCode::Char('f') => self.open_filter_picker(),
            KeyCode::Char('o') => {
                self.sort = self.sort.next();
                if let Err(error) = self.save_settings() {
                    self.status = format!(
                        "{}: {error}",
                        tr(
                            self.french,
                            "Could not save settings",
                            "Impossible d'enregistrer les réglages"
                        )
                    );
                } else {
                    self.status = format!(
                        "{}: {}",
                        tr(self.french, "Sort", "Tri"),
                        self.sort.label(self.french)
                    );
                }
            }
            KeyCode::Char('O') => {
                self.secondary_sort = match self.secondary_sort {
                    None => Some(SortOrder::DueDate),
                    Some(SortOrder::DueDate) => Some(SortOrder::Priority),
                    Some(SortOrder::Priority) => Some(SortOrder::Name),
                    Some(SortOrder::Name) => Some(SortOrder::Todoist),
                    Some(SortOrder::Todoist) => None,
                };
                if self.secondary_sort == Some(self.sort) {
                    self.secondary_sort = self.secondary_sort.map(SortOrder::next);
                }
                if let Err(error) = self.save_settings() {
                    self.status = format!("Could not save settings: {error}");
                } else {
                    self.status = format!(
                        "{}: {} → {}",
                        tr(self.french, "Subsort", "Sous-tri"),
                        self.sort.label(self.french),
                        self.secondary_sort
                            .map(|s| s.label(self.french))
                            .unwrap_or("off")
                    );
                }
            }
            KeyCode::Char('r') => match self.refresh() {
                Ok(_) => {
                    self.status = if self.offline {
                        tr(
                            self.french,
                            "Todoist unavailable · showing cached tasks",
                            "Todoist indisponible · tâches du cache affichées",
                        )
                        .into()
                    } else {
                        tr(
                            self.french,
                            "Synced with Todoist",
                            "Synchronisé avec Todoist",
                        )
                        .into()
                    }
                }
                Err(e) => {
                    self.status = format!(
                        "{}: {e}",
                        tr(self.french, "Sync failed", "Échec de la synchronisation")
                    )
                }
            },
            KeyCode::Char(' ') => {
                if let Some(i) = self.visible().get(self.selected).copied() {
                    let id = self.tasks[i].id.clone();
                    if !self.pending_subtasks.contains(&id)
                        && !self.pending_deletions.contains(&id)
                        && self.pending_completions.insert(id.clone())
                    {
                        let api = self.api.clone();
                        let tx = self.completion_tx.clone();
                        std::thread::spawn(move || {
                            let result = api.close(&id).map_err(|error| error.to_string());
                            let _ = tx.send((id, result));
                        });
                        self.status =
                            tr(self.french, "Completing task…", "Validation de la tâche…").into();
                    }
                }
            }
            KeyCode::Char('u') => {
                if !self.undo_pending {
                    self.undo_pending = true;
                    if !self.pending_completions.is_empty() {
                        self.status =
                            tr(self.french, "Undo queued…", "Annulation en attente…").into();
                    } else {
                        self.begin_undo_latest();
                        self.status = tr(
                            self.french,
                            "Finding latest completion…",
                            "Recherche de la dernière tâche terminée…",
                        )
                        .into();
                    }
                }
            }
            KeyCode::Char('d') => {
                if let Some(i) = self.visible().get(self.selected).copied() {
                    let id = self.tasks[i].id.clone();
                    if !self.pending_subtasks.contains(&id)
                        && !self.pending_completions.contains(&id)
                        && self.pending_deletions.insert(id.clone())
                    {
                        let api = self.api.clone();
                        let tx = self.completion_tx.clone();
                        std::thread::spawn(move || {
                            let result = api.delete(&id).map_err(|error| error.to_string());
                            let _ = tx.send((id, result));
                        });
                        self.status =
                            tr(self.french, "Deleting task…", "Suppression de la tâche…").into();
                    }
                }
            }
            _ => {}
        }
    }
}

fn draw(frame: &mut Frame, app: &mut App) {
    if app.settings_open {
        draw_settings(frame, app);
        return;
    }
    let area = frame.area();
    let board_mode = matches!(app.view, ViewStyle::Board);
    let chunks = Layout::vertical([
        Constraint::Length(3),
        Constraint::Length(2),
        Constraint::Min(3),
    ])
    .split(area);
    let active_filter = app
        .saved_filters
        .iter()
        .find(|filter| filter.expression == app.filter_text)
        .map(|filter| filter.name.as_str())
        .unwrap_or(if app.filter_text.is_empty() {
            tr(app.french, "all", "tout")
        } else {
            app.filter_text.as_str()
        });
    let visible_count = app.visible().len();
    let header = Paragraph::new(Line::from(vec![
        Span::styled(
            format!(" {} ", tr(app.french, "TODOIST", "TODOIST")),
            Style::default()
                .fg(Color::Black)
                .bg(Color::Rgb(116, 210, 179))
                .bold(),
        ),
        if app.offline {
            Span::styled(
                "  CACHED  ",
                Style::default().fg(Color::Black).bg(Color::Yellow).bold(),
            )
        } else {
            Span::raw("")
        },
        Span::styled(
            format!("  {}  ", app.project_name()),
            Style::default().fg(Color::White).bold(),
        ),
        Span::styled(
            format!(
                "[{}/{}]",
                app.projects
                    .iter()
                    .position(|p| p.id == app.selected_project)
                    .unwrap_or(0)
                    + 1,
                app.projects.len()
            ),
            Style::default().fg(Color::Gray),
        ),
        Span::styled(
            format!(
                "  {}: {} (v)  ",
                tr(app.french, "View", "Affichage"),
                match app.view {
                    ViewStyle::Table => tr(app.french, "Table", "Tableau"),
                    ViewStyle::Board => tr(app.french, "Board", "Colonnes"),
                    ViewStyle::List => tr(app.french, "Table", "Tableau"),
                }
            ),
            Style::default().fg(Color::Cyan),
        ),
        Span::styled(
            format!(
                "  {}: {} (o/O)  ",
                tr(app.french, "Sort", "Tri"),
                format!(
                    "{}{}",
                    app.sort.label(app.french),
                    app.secondary_sort
                        .map(|s| format!(" → {}", s.label(app.french)))
                        .unwrap_or_default()
                )
            ),
            Style::default().fg(Color::Green),
        ),
        Span::styled(
            format!(
                " {} (f): {} ",
                tr(app.french, "Filter", "Filtre"),
                active_filter,
            ),
            Style::default().fg(Color::Yellow),
        ),
        Span::styled(" · ? help ", Style::default().fg(Color::Gray)),
    ]))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(Color::Rgb(65, 76, 87))),
    );
    frame.render_widget(header, chunks[0]);
    {
        let xp = app.xp_summary();
        let stats = Paragraph::new(Line::from(vec![
            Span::styled(
                format!(
                    " {} {} ",
                    tr(app.french, "Visible", "Affichées"),
                    visible_count
                ),
                Style::default().fg(Color::Rgb(96, 190, 233)).bold(),
            ),
            Span::styled(
                format!(
                    " ·  {} {}/{} ",
                    tr(app.french, "Today", "Aujourd'hui"),
                    xp.today_count,
                    app.daily_goal,
                ),
                Style::default().fg(Color::Rgb(116, 210, 150)),
            ),
            Span::styled(
                format!(
                    " ·  {} {}{} ",
                    tr(app.french, "Streak", "Série"),
                    xp.streak_days,
                    tr(app.french, "d", "j")
                ),
                Style::default().fg(Color::Rgb(244, 190, 91)),
            ),
        ]));
        frame.render_widget(stats, chunks[1]);
    }
    let visible = app.visible();
    match app.view {
        ViewStyle::Table => render_table(frame, app, chunks[2], &visible, true),
        ViewStyle::Board => render_board(frame, app, chunks[2], &visible),
        ViewStyle::List => render_table(frame, app, chunks[2], &visible, true),
    }
    if let Some(p) = &app.prompt {
        let task_form = p.fields.len() > 1
            && p.editing.as_deref() != Some("__filter")
            && p.editing.as_deref() != Some("__save_filter");
        let width = area.width.saturating_sub(8).min(88).max(30);
        let height = if task_form {
            (p.fields.len() as u16 + p.fields[0].1.matches('\n').count() as u16 + 5)
                .min(area.height.saturating_sub(2))
        } else {
            6.min(area.height)
        };
        let popup = Rect {
            x: area.x + area.width.saturating_sub(width) / 2,
            y: area.y + area.height.saturating_sub(height) / 2,
            width,
            height,
        };
        frame.render_widget(Clear, popup);
        let label = &p.fields[p.index].0;
        let value = &p.fields[p.index].1;
        let input_line = if !task_form
            && p.index == 0
            && p.editing.as_deref() == Some("__quick_add")
        {
            let mut spans = Vec::new();
            let mut byte_offset = 0;
            for (i, word) in value.split_inclusive(char::is_whitespace).enumerate() {
                let token = word.trim_matches(|c: char| c.is_whitespace() || c == ',');
                let lower = token
                    .trim_matches(|c: char| !c.is_alphanumeric() && !matches!(c, ':' | '/' | '-'))
                    .to_lowercase();
                let recognized = token.starts_with('#')
                    || token.starts_with('/')
                    || token.starts_with('%')
                    || token.starts_with('@')
                    || token.starts_with('+')
                    || matches!(
                        lower.as_str(),
                        "today"
                            | "tomorrow"
                            | "tonight"
                            | "monday"
                            | "tuesday"
                            | "wednesday"
                            | "thursday"
                            | "friday"
                            | "saturday"
                            | "sunday"
                            | "daily"
                            | "weekly"
                            | "monthly"
                            | "yearly"
                            | "day"
                            | "days"
                            | "week"
                            | "weeks"
                            | "month"
                            | "months"
                            | "year"
                            | "years"
                            | "hour"
                            | "hours"
                            | "minute"
                            | "minutes"
                            | "every"
                            | "next"
                            | "at"
                            | "in"
                            | "within"
                            | "dans"
                            | "jours"
                            | "semaines"
                            | "mois"
                            | "ans"
                            | "heures"
                            | "aujourd'hui"
                            | "demain"
                            | "après-demain"
                            | "soir"
                            | "lundi"
                            | "mardi"
                            | "mercredi"
                            | "jeudi"
                            | "vendredi"
                            | "samedi"
                            | "dimanche"
                            | "prochain"
                            | "prochaine"
                            | "prochains"
                            | "prochaines"
                            | "dernier"
                            | "dernière"
                            | "chaque"
                            | "quotidien"
                            | "quotidienne"
                            | "hebdomadaire"
                            | "mensuel"
                            | "annuel"
                            | "janvier"
                            | "février"
                            | "mars"
                            | "avril"
                            | "mai"
                            | "juin"
                            | "juillet"
                            | "août"
                            | "septembre"
                            | "octobre"
                            | "novembre"
                            | "décembre"
                    )
                    || lower.starts_with("every-")
                    || (token.starts_with('{') && token.ends_with('}'))
                    || (token.len() == 2
                        && token.starts_with('p')
                        && matches!(token.as_bytes()[1], b'1'..=b'4'))
                    || (token.len() >= 4
                        && token.chars().any(|c| c.is_ascii_digit())
                        && (token.contains(':') || token.contains('/') || token.contains('-')))
                    || (lower.chars().any(|c| c.is_ascii_digit())
                        && lower.chars().any(char::is_alphabetic));
                let style = if recognized {
                    Style::default().fg(Color::Magenta).bold()
                } else {
                    Style::default().fg(Color::White)
                };
                if p.cursor >= byte_offset && p.cursor < byte_offset + word.len() {
                    let split = p.cursor - byte_offset;
                    spans.push(Span::styled(word[..split].to_string(), style));
                    spans.push(Span::styled("▏", Style::default().fg(Color::Cyan).bold()));
                    spans.push(Span::styled(word[split..].to_string(), style));
                } else {
                    spans.push(Span::styled(word.to_string(), style));
                }
                byte_offset += word.len();
                if i > 100 {
                    break;
                }
            }
            if p.cursor >= byte_offset {
                spans.push(Span::styled("▏", Style::default().fg(Color::Cyan).bold()));
            }
            Line::from(spans)
        } else {
            Line::from(format!("{label}: {value}_"))
        };
        let mut lines = vec![
            Line::from(Span::styled(
                p.title.clone(),
                Style::default().fg(Color::Cyan).bold(),
            )),
            Line::from(""),
        ];
        if task_form {
            for (index, (field, content)) in p.fields.iter().enumerate() {
                let selected = index == p.index;
                let mut content_lines = content.split('\n');
                let first = content_lines.next().unwrap_or("");
                let mut field_spans = vec![Span::styled(
                    format!("{} {}: ", if selected { "›" } else { " " }, field),
                    Style::default()
                        .fg(if selected { Color::Cyan } else { Color::Gray })
                        .bold(),
                )];
                if selected {
                    let cursor = p.cursor.min(first.len());
                    let cursor = if first.is_char_boundary(cursor) {
                        cursor
                    } else {
                        first.len()
                    };
                    field_spans.push(Span::styled(
                        &first[..cursor],
                        Style::default().fg(Color::White),
                    ));
                    field_spans.push(Span::styled("▏", Style::default().fg(Color::Cyan).bold()));
                    field_spans.push(Span::styled(
                        &first[cursor..],
                        Style::default().fg(Color::White),
                    ));
                } else {
                    field_spans.push(Span::styled(
                        if first.is_empty() && content.is_empty() {
                            "(none)"
                        } else {
                            first
                        },
                        Style::default().fg(Color::Gray),
                    ));
                }
                lines.push(Line::from(field_spans));
                for (line_index, line) in content_lines.enumerate() {
                    lines.push(Line::from(vec![
                        Span::raw("  "),
                        Span::styled(
                            format!(
                                "{line}{}",
                                if selected && line_index + 1 == content.matches('\n').count() {
                                    "_"
                                } else {
                                    ""
                                }
                            ),
                            Style::default().fg(if selected { Color::White } else { Color::Gray }),
                        ),
                    ]));
                }
            }
            lines.push(Line::from(Span::styled(
                tr(
                    app.french,
                    "←/→ · Home/End: move cursor · Enter/Tab: next · Esc: cancel",
                    "←/→ · Home/Fin : déplacer le curseur · Entrée/Tab : suivant · Échap : annuler",
                ),
                Style::default().fg(Color::DarkGray),
            )));
        } else {
            lines.push(Line::from(""));
            lines.push(input_line);
            lines.push(Line::from(if p.editing.as_deref() == Some("__quick_add") {
                tr(
                    app.french,
                    "←/→ · Home/End · Enter/Ctrl+Enter: add · Esc",
                    "←/→ · Home/Fin · Entrée/Ctrl+Entrée : ajouter · Échap",
                )
            } else {
                tr(
                    app.french,
                    "Enter: next/save · Esc: cancel",
                    "Entrée : suivant/enregistrer · Échap : annuler",
                )
            }));
        }
        let form = Paragraph::new(lines).block(
            Block::default()
                .title(format!(" {} ", p.title))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Color::Cyan)),
        );
        frame.render_widget(form, popup);
    }
    if app.filter_picker_open {
        draw_filter_picker(frame, app);
    }
    if app.shortcuts_open {
        draw_shortcuts(frame, app, board_mode);
    }
}

fn draw_shortcuts(frame: &mut Frame, app: &App, board_mode: bool) {
    let area = frame.area();
    let width = area.width.saturating_sub(8).min(48).max(30);
    let height = 17.min(area.height.saturating_sub(2));
    let popup = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let rows = [
        (
            "j / k  ↑ / ↓",
            tr(app.french, "Move through tasks", "Parcourir les tâches"),
        ),
        (
            if board_mode {
                "h / l  ← / →"
            } else {
                "[ / ]  h / l"
            },
            if board_mode {
                tr(app.french, "Move between columns", "Changer de colonne")
            } else {
                tr(app.french, "Switch project", "Changer de projet")
            },
        ),
        (
            "[ / ]",
            tr(app.french, "Switch project", "Changer de projet"),
        ),
        ("n", tr(app.french, "New task", "Nouvelle tâche")),
        ("a", tr(app.french, "New subtask", "Nouvelle sous-tâche")),
        ("e", tr(app.french, "Edit task", "Modifier la tâche")),
        (
            "Space",
            tr(app.french, "Complete task", "Terminer la tâche"),
        ),
        ("u", tr(app.french, "Undo", "Annuler")),
        ("d", tr(app.french, "Delete task", "Supprimer la tâche")),
        ("r", tr(app.french, "Sync", "Synchroniser")),
        ("f", tr(app.french, "Filters", "Filtres")),
        ("v  o / O", tr(app.french, "View / sort", "Vue / tri")),
        ("Tab", tr(app.french, "Settings", "Réglages")),
        ("? / Esc", tr(app.french, "Close help", "Fermer l'aide")),
        ("q", tr(app.french, "Quit", "Quitter")),
    ];
    let lines = rows
        .iter()
        .map(|(key, action)| {
            Line::from(vec![
                Span::styled(
                    format!("{key:<13}"),
                    Style::default().fg(Color::Rgb(116, 210, 179)).bold(),
                ),
                Span::raw(*action),
            ])
        })
        .collect::<Vec<_>>();
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines)
            .style(
                Style::default()
                    .fg(Color::Rgb(238, 232, 224))
                    .bg(Color::Rgb(38, 43, 51)),
            )
            .block(
                Block::default()
                    .title(tr(app.french, " Shortcuts ", " Raccourcis "))
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(Color::Rgb(116, 210, 179)))
                    .style(Style::default().bg(Color::Rgb(38, 43, 51))),
            ),
        popup,
    );
}

fn draw_filter_picker(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let filters = app
        .built_in_filters()
        .into_iter()
        .chain(app.saved_filters.iter().cloned())
        .collect::<Vec<_>>();
    let width = area.width.saturating_sub(8).min(76).max(24);
    let height = (filters.len() as u16 + 4).min(area.height.saturating_sub(4).max(5));
    let popup = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, popup);
    let items = filters
        .iter()
        .map(|filter| {
            let suffix = if filter.expression.is_empty() {
                String::new()
            } else {
                format!("  ·  {}", filter.expression)
            };
            ListItem::new(Line::from(vec![
                Span::styled(
                    filter.name.clone(),
                    Style::default().fg(Color::White).bold(),
                ),
                Span::styled(suffix, Style::default().fg(Color::Gray)),
            ]))
        })
        .collect::<Vec<_>>();
    let list = List::new(items)
        .block(
            Block::default()
                .title(tr(
                    app.french,
                    " Filters · Enter apply · c custom · s save · d delete ",
                    " Filtres · Entrée appliquer · c perso · s enregistrer · d supprimer ",
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Color::Cyan))
                .style(Style::default().bg(Color::Rgb(20, 23, 29))),
        )
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(52, 66, 80))
                .fg(Color::White)
                .bold(),
        )
        .highlight_symbol("› ");
    let mut state = ListState::default();
    state.select((!filters.is_empty()).then_some(app.filter_picker_index.min(filters.len() - 1)));
    frame.render_stateful_widget(list, popup, &mut state);
}

fn draw_settings(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let chunks = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(9),
        Constraint::Length(3),
    ])
    .margin(1)
    .split(area);
    let title = Paragraph::new(Line::from(vec![
        Span::styled(
            " TODOIST ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Rgb(116, 210, 179))
                .bold(),
        ),
        Span::styled(
            format!("  {}  ", tr(app.french, "Settings", "Réglages")),
            Style::default().fg(Color::White).bold(),
        ),
    ]))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(Color::Rgb(65, 76, 87))),
    );
    frame.render_widget(title, chunks[0]);

    let language = match app.language {
        Language::Auto => tr(app.french, "Automatic", "Automatique"),
        Language::English => tr(app.french, "English", "Anglais"),
        Language::French => tr(app.french, "French", "Français"),
    };
    let default_project = app
        .default_project
        .as_ref()
        .and_then(|id| app.projects.iter().find(|p| &p.id == id))
        .map(|p| p.name.as_str())
        .unwrap_or(tr(app.french, "Not set", "Non défini"));
    let default_view = match app.view {
        ViewStyle::Table => tr(app.french, "Table", "Tableau"),
        ViewStyle::Board => tr(app.french, "Board", "Colonnes"),
        ViewStyle::List => tr(app.french, "Table", "Tableau"),
    };
    let filter_choices = app
        .built_in_filters()
        .into_iter()
        .chain(app.saved_filters.iter().cloned())
        .collect::<Vec<_>>();
    let default_filter = app.default_filter.as_deref().unwrap_or("");
    let default_filter_label = filter_choices
        .iter()
        .find(|filter| filter.expression == default_filter)
        .map(|filter| filter.name.as_str())
        .unwrap_or(if default_filter.is_empty() {
            tr(app.french, "All tasks", "Toutes les tâches")
        } else {
            default_filter
        });
    let board_columns_value = if app.board_columns.fract() == 0.0 {
        format!("{:.0}", app.board_columns)
    } else {
        format!("{:.1}", app.board_columns)
    };
    let daily_goal_value = app.daily_goal.to_string();
    let rows = [
        (tr(app.french, "Language", "Langue"), language),
        (
            tr(app.french, "Default project", "Projet par défaut"),
            default_project,
        ),
        (
            tr(app.french, "Default view", "Vue par défaut"),
            default_view,
        ),
        (
            tr(app.french, "Default filter", "Filtre par défaut"),
            default_filter_label,
        ),
        (
            tr(app.french, "Board columns", "Colonnes du tableau"),
            board_columns_value.as_str(),
        ),
        (
            tr(app.french, "Daily task goal", "Objectif quotidien"),
            daily_goal_value.as_str(),
        ),
        (
            tr(app.french, "Save and close", "Enregistrer et fermer"),
            "↵",
        ),
    ];
    let items = rows
        .iter()
        .map(|(label, value)| {
            ListItem::new(Line::from(vec![
                Span::styled(format!("{label:<24}"), Style::default().fg(Color::Gray)),
                Span::styled(*value, Style::default().fg(Color::White).bold()),
            ]))
        })
        .collect::<Vec<_>>();
    let list = List::new(items)
        .block(
            Block::default()
                .title(tr(app.french, " Preferences ", " Préférences "))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Color::Rgb(65, 76, 87))),
        )
        .highlight_style(Style::default().bg(Color::Rgb(39, 57, 55)).fg(Color::White))
        .highlight_symbol("› ");
    let mut state = ListState::default();
    state.select(Some(app.settings_cursor));
    frame.render_stateful_widget(list, chunks[1], &mut state);
    let help = Paragraph::new(tr(
        app.french,
        "↑/↓ choose · ←/→ change · Shift: 1 column · Enter save · Esc discard",
        "↑/↓ choisir · ←/→ modifier · Maj : 1 colonne · Entrée enregistrer · Échap annuler",
    ))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(Color::Rgb(65, 76, 87))),
    );
    frame.render_widget(help, chunks[2]);
}

fn card_block(title: String) -> Block<'static> {
    Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::Rgb(65, 76, 87)))
}

fn due_text(task: &Task) -> Option<&str> {
    task.due.as_ref().map(|d| {
        if d.string.is_empty() {
            d.date.as_str()
        } else {
            d.string.as_str()
        }
    })
}

fn due_color(task: &Task) -> Color {
    let Some(date) = task.due.as_ref().and_then(|due| {
        NaiveDate::parse_from_str(&due.date[..due.date.len().min(10)], "%Y-%m-%d").ok()
    }) else {
        return Color::Gray;
    };
    let days = (date - Local::now().date_naive()).num_days();
    match days {
        n if n < 0 => Color::Rgb(255, 95, 95),
        0 => Color::Rgb(110, 205, 135),
        1 => Color::Rgb(255, 190, 70),
        _ => Color::Rgb(190, 145, 236),
    }
}

fn task_title(task: &Task) -> String {
    if task.parent_id.is_some() {
        format!("↳ {}", task.content)
    } else {
        task.content.clone()
    }
}

fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let extra = usize::from(!current.is_empty());
        if current.chars().count() + extra + word.chars().count() <= width {
            if extra > 0 {
                current.push(' ');
            }
            current.push_str(word);
            continue;
        }
        if !current.is_empty() {
            lines.push(std::mem::take(&mut current));
        }
        let chars = word.chars().collect::<Vec<_>>();
        for chunk in chars.chunks(width) {
            let part = chunk.iter().collect::<String>();
            if part.chars().count() == width {
                lines.push(part);
            } else {
                current = part;
            }
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

fn section_text<'a>(app: &'a App, task: &Task) -> &'a str {
    task.section_id
        .as_ref()
        .and_then(|id| app.sections.iter().find(|s| &s.id == id))
        .map(|s| s.name.as_str())
        .unwrap_or(if app.french {
            "Sans section"
        } else {
            "No section"
        })
}

fn render_table(frame: &mut Frame, app: &mut App, area: Rect, visible: &[usize], list_view: bool) {
    let category_for = |index: usize| {
        let mut task = &app.tasks[index];
        while let Some(parent_id) = task.parent_id.as_deref() {
            if let Some(parent) = app.tasks.iter().find(|candidate| candidate.id == parent_id) {
                task = parent;
            } else {
                break;
            }
        }
        task.section_id.clone()
    };
    let ordered = if list_view {
        let mut grouped = Vec::with_capacity(visible.len());
        let mut categories = vec![None];
        categories.extend(
            app.sections
                .iter()
                .filter(|section| section.project_id == app.selected_project)
                .map(|section| Some(section.id.clone())),
        );
        for &index in visible {
            let category = category_for(index);
            if !categories.contains(&category) {
                categories.push(category);
            }
        }
        for category in categories {
            grouped.extend(
                visible
                    .iter()
                    .copied()
                    .filter(|index| category_for(*index) == category),
            );
        }
        grouped
    } else {
        visible.to_vec()
    };
    let mut rows = Vec::new();
    let mut selected_row = None;
    let mut selected_section_heading = None;
    let mut last_category: Option<Option<String>> = None;
    for &i in &ordered {
        let task = &app.tasks[i];
        if list_view {
            let category = category_for(i);
            if last_category.as_ref() != Some(&category) {
                let heading = category
                    .as_deref()
                    .and_then(|id| app.sections.iter().find(|section| section.id == id))
                    .map(|section| section.name.clone())
                    .unwrap_or_else(|| tr(app.french, "No section", "Sans section").to_string());
                let count = ordered
                    .iter()
                    .filter(|index| category_for(**index) == category)
                    .count();
                let heading_cells = vec![
                    Cell::from(""),
                    Cell::from(format!("{}  ·  {}", heading, count)),
                    Cell::from(""),
                ];
                let heading_row = rows.len();
                rows.push(
                    Row::new(heading_cells)
                        .style(Style::default().fg(Color::Rgb(122, 176, 190)).bold())
                        .top_margin(1)
                        .bottom_margin(1),
                );
                if visible.get(app.selected) == Some(&i) {
                    selected_section_heading = Some(heading_row);
                }
                last_category = Some(category);
            }
        }
        if visible.get(app.selected) == Some(&i) {
            selected_row = Some(rows.len());
        }
        let priority = match task.priority {
            4 => ("P1", Color::Red),
            3 => ("P2", Color::Yellow),
            2 => ("P3", Color::Cyan),
            _ => ("P4", Color::Gray),
        };
        let title = if list_view {
            let mut depth: usize = 0;
            let mut parent_id = task.parent_id.as_deref();
            while let Some(id) = parent_id {
                depth += 1;
                parent_id = app
                    .tasks
                    .iter()
                    .find(|candidate| candidate.id == id)
                    .and_then(|parent| parent.parent_id.as_deref());
            }
            format!(
                "{}{}",
                "  ".repeat(depth.saturating_sub(1)),
                task_title(task)
            )
        } else {
            task_title(task)
        };
        let mut cells = vec![
            Cell::from(priority.0).style(Style::default().fg(priority.1).bold()),
            Cell::from(title),
            Cell::from(due_text(task).unwrap_or("").to_string())
                .style(Style::default().fg(due_color(task))),
        ];
        if !list_view {
            cells.push(
                Cell::from(section_text(app, task).to_string())
                    .style(Style::default().fg(Color::Cyan)),
            );
        }
        cells.push(Cell::from(task.labels.join(", ")).style(Style::default().fg(Color::Magenta)));
        rows.push(Row::new(cells).style(
            if app.pending_completions.contains(&task.id)
                || app.pending_subtasks.contains(&task.id)
                || app.pending_creations.contains(&task.id)
                || app.pending_deletions.contains(&task.id)
            {
                Style::default().fg(Color::DarkGray)
            } else if visible.get(app.selected) == Some(&i) {
                Style::default()
                    .bg(Color::Rgb(39, 57, 55))
                    .fg(Color::White)
                    .bold()
            } else {
                Style::default()
            },
        ));
    }
    let title = format!(
        " {} · {} {} ",
        app.project_name(),
        visible.len(),
        tr(app.french, "tasks", "tâches")
    );
    let widths = if list_view {
        vec![
            Constraint::Length(4),
            Constraint::Min(24),
            Constraint::Length(18),
            Constraint::Length(22),
        ]
    } else {
        vec![
            Constraint::Length(4),
            Constraint::Min(24),
            Constraint::Length(18),
            Constraint::Length(18),
            Constraint::Length(22),
        ]
    };
    let table = Table::new(rows, widths).block(card_block(title));
    // Stateful table rendering keeps the selected task in the viewport as the
    // cursor moves beyond the rows currently visible on screen.
    app.table_state.select(selected_row);
    if let (Some(selected_row), Some(heading_row)) = (selected_row, selected_section_heading)
        && selected_row == heading_row + 1
        && app.table_state.offset() > heading_row
    {
        *app.table_state.offset_mut() = heading_row;
    }
    frame.render_stateful_widget(table, area, &mut app.table_state);
}

fn board_column_key(section_id: Option<&str>) -> String {
    section_id.unwrap_or("__no_section__").to_string()
}

fn board_dimensions(app: &App, width: u16, height: u16) -> (u16, u16) {
    let section_count = app
        .sections
        .iter()
        .filter(|section| section.project_id == app.selected_project)
        .count();
    let has_unsectioned = app
        .tasks
        .iter()
        .any(|task| task.project_id == app.selected_project && task.section_id.is_none());
    let count = section_count + usize::from(has_unsectioned || section_count == 0);
    let slots = app.board_columns.min(count.max(1) as f32);
    let column_width = ((width as f32 / slots).floor() as u16).max(1);
    (column_width, height.saturating_sub(2).max(1))
}

fn board_groups(
    app: &App,
    visible: &[usize],
    section_id: Option<&str>,
) -> Vec<(usize, Vec<usize>)> {
    let in_section = visible
        .iter()
        .copied()
        .filter(|index| app.tasks[*index].section_id.as_deref() == section_id)
        .collect::<Vec<_>>();
    let mut groups = Vec::new();
    let mut used = HashSet::new();
    for &index in &in_section {
        if used.contains(&index) {
            continue;
        }
        let task = &app.tasks[index];
        let parent_visible = task.parent_id.as_ref().is_some_and(|parent_id| {
            in_section
                .iter()
                .any(|candidate| app.tasks[*candidate].id == *parent_id)
        });
        if parent_visible {
            continue;
        }
        let mut members = vec![index];
        used.insert(index);
        let mut parents = vec![task.id.as_str()];
        while let Some(parent_id) = parents.pop() {
            for &candidate in &in_section {
                if !used.contains(&candidate)
                    && app.tasks[candidate].parent_id.as_deref() == Some(parent_id)
                {
                    members.push(candidate);
                    used.insert(candidate);
                    parents.push(app.tasks[candidate].id.as_str());
                }
            }
        }
        groups.push((index, members));
    }
    groups
}

fn board_column_task_order(app: &App, visible: &[usize], section_id: Option<&str>) -> Vec<usize> {
    board_groups(app, visible, section_id)
        .into_iter()
        .flat_map(|(_, members)| members)
        .collect()
}

fn board_task_lines(
    task: &Task,
    selected: bool,
    width: usize,
    child: bool,
    pending: bool,
) -> Vec<Line<'static>> {
    let title = if child {
        format!("↳ {}", task.content)
    } else {
        task.content.clone()
    };
    let title_lines = wrap_text(&title, width.saturating_sub(2).max(1));
    let prefix = if selected { "› " } else { "  " };
    let mut lines = title_lines
        .into_iter()
        .enumerate()
        .map(|(index, text)| {
            let start = if index == 0 { prefix } else { "  " };
            Line::from(Span::styled(
                format!("{start}{text}"),
                Style::default()
                    .fg(if pending {
                        Color::DarkGray
                    } else {
                        Color::White
                    })
                    .bold(),
            ))
        })
        .collect::<Vec<_>>();
    if let Some(due) = due_text(task) {
        lines.extend(
            wrap_text(due, width.saturating_sub(2).max(1))
                .into_iter()
                .map(|text| {
                    Line::from(Span::styled(
                        format!("  {text}"),
                        Style::default().fg(if pending {
                            Color::DarkGray
                        } else {
                            due_color(task)
                        }),
                    ))
                }),
        );
    }
    if !task.labels.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("  {}", task.labels.join(", ")),
            Style::default().fg(if pending {
                Color::DarkGray
            } else {
                Color::Gray
            }),
        )));
    }
    lines
}

fn board_group_lines(app: &App, group: &(usize, Vec<usize>), width: usize) -> Vec<Line<'static>> {
    let selected_task = app.visible().get(app.selected).copied();
    let mut lines = Vec::new();
    for &index in &group.1 {
        lines.extend(board_task_lines(
            &app.tasks[index],
            selected_task == Some(index),
            width,
            index != group.0,
            app.pending_completions.contains(&app.tasks[index].id)
                || app.pending_subtasks.contains(&app.tasks[index].id)
                || app.pending_creations.contains(&app.tasks[index].id)
                || app.pending_deletions.contains(&app.tasks[index].id),
        ));
    }
    lines
}

fn board_group_selected_line_offset(app: &App, group: &(usize, Vec<usize>)) -> usize {
    let selected = app.visible().get(app.selected).copied();
    let width = crossterm::terminal::size()
        .map(|(columns, _)| {
            board_dimensions(app, columns, 40)
                .0
                .saturating_sub(4)
                .max(1) as usize
        })
        .unwrap_or(30);
    let mut line_offset = 0;
    for &index in &group.1 {
        if Some(index) == selected {
            return line_offset;
        }
        line_offset +=
            board_task_lines(&app.tasks[index], false, width, index != group.0, false).len();
    }
    line_offset
}

fn board_group_is_visible(
    app: &App,
    groups: &[(usize, Vec<usize>)],
    offset: usize,
    target: usize,
    selected_line: usize,
    width: u16,
    inner_height: u16,
) -> bool {
    let mut y = 0u16;
    for (relative, group) in groups
        .iter()
        .skip(offset)
        .take(target.saturating_sub(offset) + 1)
        .enumerate()
    {
        if y >= inner_height {
            return false;
        }
        if offset + relative == target {
            return y.saturating_add(1).saturating_add(selected_line as u16) < inner_height;
        }
        let lines = board_group_lines(app, group, width.saturating_sub(4).max(1) as usize);
        y = y.saturating_add(lines.len() as u16).saturating_add(2);
    }
    true
}

fn render_board(frame: &mut Frame, app: &App, area: Rect, visible: &[usize]) {
    let mut columns = app
        .sections
        .iter()
        .filter(|s| s.project_id == app.selected_project)
        .map(|s| (Some(s.id.as_str()), s.name.as_str()))
        .collect::<Vec<_>>();
    if app
        .tasks
        .iter()
        .any(|t| t.project_id == app.selected_project && t.section_id.is_none())
        || columns.is_empty()
    {
        columns.insert(0, (None, tr(app.french, "No section", "Sans section")));
    }
    let total = columns.len();
    let shown = app.board_columns.min(total as f32).max(1.0);
    let width = ((area.width as f32 / shown).floor() as u16).max(1);
    let offset = app
        .board_scroll
        .min(total.saturating_sub(shown.ceil() as usize));
    let offset_pixels = width * offset as u16;
    for index in 0..total {
        let column_x = area.x as i64 + index as i64 * width as i64 - offset_pixels as i64;
        let column_right = column_x + width as i64;
        if column_right <= area.x as i64 {
            continue;
        }
        if column_x >= area.right() as i64 {
            break;
        }
        let (section_id, title) = columns[index];
        let x = column_x.max(area.x as i64) as u16;
        let column_area = Rect {
            x,
            y: area.y,
            width: (column_right.min(area.right() as i64) - x as i64) as u16,
            height: area.height,
        };
        let clipped_left = column_x < area.x as i64;
        let clipped_right = column_right > area.right() as i64;
        let task_indexes = visible
            .iter()
            .filter(|i| app.tasks[**i].section_id.as_deref() == section_id)
            .count();
        let groups = board_groups(app, visible, section_id);
        let mut column_borders = Borders::TOP | Borders::BOTTOM;
        if !clipped_left {
            column_borders |= Borders::LEFT;
        }
        if !clipped_right {
            column_borders |= Borders::RIGHT;
        }
        let column = Block::default()
            .title(format!(" {} · {} ", title, task_indexes))
            .borders(column_borders)
            .border_type(BorderType::Rounded)
            .border_style(
                Style::default().fg(if app.board_focus.as_deref() == section_id {
                    Color::Cyan
                } else {
                    Color::Rgb(74, 91, 104)
                }),
            );
        let inner = column.inner(column_area);
        frame.render_widget(column, column_area);
        let key = board_column_key(section_id);
        let offset = app.board_vertical_offsets.get(&key).copied().unwrap_or(0);
        let mut y = inner.y;
        for group in groups.iter().skip(offset) {
            if y >= inner.bottom() {
                break;
            }
            let task = &app.tasks[group.0];
            let available_text_width = width.saturating_sub(4).max(1) as usize;
            let selected_task = visible.get(app.selected).copied().filter(|index| {
                app.tasks[*index].section_id.as_deref() == app.board_focus.as_deref()
            });
            let root_lines = board_task_lines(
                task,
                selected_task == Some(group.0),
                available_text_width,
                false,
                app.pending_completions.contains(&task.id)
                    || app.pending_subtasks.contains(&task.id)
                    || app.pending_creations.contains(&task.id)
                    || app.pending_deletions.contains(&task.id),
            );
            let mut child_lines = Vec::new();
            let mut selected_child_offset = None;
            for &child_index in group.1.iter().skip(1) {
                if selected_task == Some(child_index) {
                    selected_child_offset = Some(child_lines.len());
                }
                child_lines.extend(board_task_lines(
                    &app.tasks[child_index],
                    selected_task == Some(child_index),
                    available_text_width,
                    true,
                    app.pending_completions.contains(&app.tasks[child_index].id)
                        || app.pending_subtasks.contains(&app.tasks[child_index].id)
                        || app.pending_creations.contains(&app.tasks[child_index].id)
                        || app.pending_deletions.contains(&app.tasks[child_index].id),
                ));
            }
            let max_child_lines = inner
                .height
                .saturating_sub(root_lines.len() as u16)
                .saturating_sub(2) as usize;
            let child_start = selected_child_offset
                .filter(|offset| *offset >= max_child_lines && max_child_lines > 0)
                .map(|offset| offset + 1 - max_child_lines)
                .unwrap_or(0);
            let mut lines = root_lines;
            lines.extend(
                child_lines
                    .into_iter()
                    .skip(child_start)
                    .take(max_child_lines),
            );
            let color = if app.pending_completions.contains(&task.id)
                || app.pending_subtasks.contains(&task.id)
                || app.pending_creations.contains(&task.id)
                || app.pending_deletions.contains(&task.id)
            {
                Color::DarkGray
            } else {
                match task.priority {
                    4 => Color::Rgb(255, 94, 91),
                    3 => Color::Rgb(255, 159, 67),
                    2 => Color::Rgb(74, 157, 255),
                    _ => Color::Rgb(139, 147, 154),
                }
            };
            let height = lines.len().saturating_add(2) as u16;
            let display_height = height.min(inner.bottom().saturating_sub(y));
            let vertically_clipped = display_height < height;
            let mut card_borders = Borders::TOP;
            if !vertically_clipped {
                card_borders |= Borders::BOTTOM;
            }
            if !clipped_left {
                card_borders |= Borders::LEFT;
            }
            if !clipped_right {
                card_borders |= Borders::RIGHT;
            }
            let card = Paragraph::new(lines).block(
                Block::default()
                    .borders(card_borders)
                    .border_type(BorderType::Rounded)
                    .border_style(
                        Style::default().fg(color).add_modifier(
                            if group
                                .1
                                .iter()
                                .any(|index| visible.get(app.selected).copied() == Some(*index))
                            {
                                Modifier::BOLD
                            } else {
                                Modifier::empty()
                            },
                        ),
                    ),
            );
            frame.render_widget(
                card,
                Rect {
                    x: inner.x,
                    y,
                    width: inner.width,
                    height: display_height,
                },
            );
            y = y.saturating_add(height);
            if vertically_clipped {
                break;
            }
        }
    }
}

fn main() -> Result<()> {
    let token =
        env::var("TODOIST_API_TOKEN").context("Set TODOIST_API_TOKEN to your Todoist API token")?;
    let api = Todoist::new(token)?;
    let settings = fs::read_to_string(settings_path())
        .ok()
        .and_then(|text| serde_json::from_str::<Settings>(&text).ok())
        .unwrap_or_default();
    let french = match settings.language {
        Language::Auto => is_french(),
        Language::English => false,
        Language::French => true,
    };
    let (completion_tx, completion_rx) = mpsc::channel();
    let (undo_tx, undo_rx) = mpsc::channel();
    let (subtask_tx, subtask_rx) = mpsc::channel();
    let (create_tx, create_rx) = mpsc::channel();
    let mut app = App {
        api,
        offline: false,
        tasks: Vec::new(),
        projects: Vec::new(),
        sections: Vec::new(),
        completions: HashMap::new(),
        completion_priorities: HashMap::new(),
        selected_project: settings.default_project_id.clone().unwrap_or_default(),
        default_project: settings.default_project_id.clone(),
        view: settings.view,
        language: settings.language,
        french,
        settings_open: false,
        settings_cursor: 0,
        original_settings: settings.clone(),
        original_selected_project: settings.default_project_id.unwrap_or_default(),
        board_scroll: 0,
        board_focus: None,
        board_vertical_offsets: HashMap::new(),
        sort: settings.sort,
        secondary_sort: settings.secondary_sort,
        board_columns: settings.board_columns,
        daily_goal: settings.daily_goal,
        saved_filters: settings.saved_filters.clone(),
        default_filter: settings.default_filter.clone(),
        filter_picker_open: false,
        filter_picker_index: 0,
        shortcuts_open: false,
        selected: 0,
        table_state: TableState::default(),
        filter_text: String::new(),
        filter: Filter::parse("").unwrap(),
        status: tr(french, "Connecting to Todoist…", "Connexion à Todoist…").into(),
        prompt: None,
        pending_completions: HashSet::new(),
        undo_pending: false,
        undo_in_flight: false,
        undo_tx,
        undo_rx,
        pending_subtasks: HashSet::new(),
        pending_deletions: HashSet::new(),
        completion_tx,
        completion_rx,
        subtask_tx,
        subtask_rx,
        create_tx,
        create_rx,
        pending_creations: HashSet::new(),
        should_quit: false,
    };
    if let Some(expression) = app.default_filter.clone() {
        if let Ok(parsed) = Filter::parse(&expression) {
            app.filter_text = expression;
            app.filter = parsed;
        }
    }
    app.refresh()
        .context("loading Todoist tasks or local cache")?;
    app.select_top_left();
    app.status = if app.offline {
        tr(
            app.french,
            "Todoist unavailable · showing cached tasks",
            "Todoist indisponible · tâches du cache affichées",
        )
        .into()
    } else {
        tr(
            app.french,
            "Ready · synced with Todoist",
            "Prêt · synchronisé avec Todoist",
        )
        .into()
    };
    enable_raw_mode()?;
    let mut out = io::stdout();
    execute!(out, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(out);
    let mut terminal = Terminal::new(backend)?;
    let result = run(&mut terminal, &mut app);
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    result
}
fn run(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &mut App) -> Result<()> {
    while !app.should_quit {
        while let Ok((pending_id, result)) = app.create_rx.try_recv() {
            app.pending_creations.remove(&pending_id);
            match result {
                Ok(created) => {
                    if let Some(task) = app.tasks.iter_mut().find(|task| task.id == pending_id) {
                        *task = created;
                    };
                    let _ = app.save_cache();
                    app.status = tr(app.french, "Task added", "Tâche ajoutée").into();
                }
                Err(error) => {
                    app.tasks.retain(|task| task.id != pending_id);
                    app.selected = app.selected.min(app.visible().len().saturating_sub(1));
                    app.status = format!(
                        "{}: {error}",
                        tr(app.french, "Todoist error", "Erreur Todoist")
                    );
                }
            }
        }
        while let Ok((id, result)) = app.completion_rx.try_recv() {
            if app.pending_deletions.remove(&id) {
                match result {
                    Ok(()) => {
                        let mut removed = HashSet::from([id.clone()]);
                        let mut changed = true;
                        while changed {
                            changed = false;
                            for task in &app.tasks {
                                if task
                                    .parent_id
                                    .as_ref()
                                    .is_some_and(|parent| removed.contains(parent))
                                    && removed.insert(task.id.clone())
                                {
                                    changed = true;
                                }
                            }
                        }
                        app.tasks.retain(|task| !removed.contains(&task.id));
                        app.selected = app.selected.min(app.visible().len().saturating_sub(1));
                        let _ = app.save_cache();
                        app.status = tr(app.french, "Task deleted", "Tâche supprimée").into();
                    }
                    Err(error) => {
                        app.status = format!(
                            "{}: {error}",
                            tr(app.french, "Todoist error", "Erreur Todoist")
                        )
                    }
                }
                continue;
            }
            app.pending_completions.remove(&id);
            match result {
                Ok(()) => {
                    let mut removed = HashSet::from([id.clone()]);
                    let mut changed = true;
                    while changed {
                        changed = false;
                        for task in &app.tasks {
                            if task
                                .parent_id
                                .as_ref()
                                .is_some_and(|parent| removed.contains(parent))
                                && removed.insert(task.id.clone())
                            {
                                changed = true;
                            }
                        }
                    }
                    app.tasks.retain(|task| !removed.contains(&task.id));
                    app.selected = app.selected.min(app.visible().len().saturating_sub(1));
                    let xp_sync_failed = match app.api.recent_completions() {
                        Ok(priorities) => {
                            app.completions = priorities
                                .iter()
                                .map(|(date, items)| (*date, items.len()))
                                .collect();
                            app.completion_priorities = priorities;
                            false
                        }
                        Err(error) => {
                            app.status = format!(
                                "{}: {error}",
                                tr(
                                    app.french,
                                    "Completion sync failed",
                                    "Échec de la synchro des tâches terminées"
                                )
                            );
                            true
                        }
                    };
                    let _ = app.save_cache();
                    if !xp_sync_failed {
                        app.status = tr(app.french, "Task completed", "Tâche terminée").into();
                    };
                }
                Err(error) => {
                    app.status = format!(
                        "{}: {error}",
                        tr(app.french, "Todoist error", "Erreur Todoist")
                    )
                }
            }
            if app.undo_pending && app.pending_completions.is_empty() && !app.undo_in_flight {
                app.begin_undo_latest();
                app.status = tr(
                    app.french,
                    "Finding latest completion…",
                    "Recherche de la dernière tâche terminée…",
                )
                .into();
            }
        }
        while let Ok((task, result)) = app.undo_rx.try_recv() {
            app.undo_pending = false;
            app.undo_in_flight = false;
            match result {
                Ok(()) => {
                    let Some(task) = task else {
                        app.status = tr(
                            app.french,
                            "No completed tasks found",
                            "Aucune tâche terminée",
                        )
                        .into();
                        continue;
                    };
                    if !app.tasks.iter().any(|active| active.id == task.id) {
                        app.tasks.push(task.clone());
                    }
                    app.selected = app
                        .tasks
                        .iter()
                        .position(|active| active.id == task.id)
                        .and_then(|index| {
                            app.visible().iter().position(|visible| *visible == index)
                        })
                        .unwrap_or(app.selected);
                    let xp_sync_failed = match app.api.recent_completions() {
                        Ok(priorities) => {
                            app.completions = priorities
                                .iter()
                                .map(|(date, items)| (*date, items.len()))
                                .collect();
                            app.completion_priorities = priorities;
                            false
                        }
                        Err(error) => {
                            app.status = format!(
                                "{}: {error}",
                                tr(
                                    app.french,
                                    "Completion sync failed",
                                    "Échec de la synchro des tâches terminées"
                                )
                            );
                            true
                        }
                    };
                    let _ = app.save_cache();
                    if !xp_sync_failed {
                        app.status =
                            tr(app.french, "Completion undone", "Validation annulée").into();
                    }
                }
                Err(error) => {
                    app.status = format!(
                        "{}: {error}",
                        tr(app.french, "Todoist error", "Erreur Todoist")
                    );
                }
            }
        }
        while let Ok((pending_id, result)) = app.subtask_rx.try_recv() {
            app.pending_subtasks.remove(&pending_id);
            match result {
                Ok(created) => {
                    if let Some(placeholder) =
                        app.tasks.iter_mut().find(|task| task.id == pending_id)
                    {
                        *placeholder = created;
                    };
                    let _ = app.save_cache();
                    app.status = tr(app.french, "Subtask added", "Sous-tâche ajoutée").into();
                }
                Err(error) => {
                    app.tasks.retain(|task| task.id != pending_id);
                    app.selected = app.selected.min(app.visible().len().saturating_sub(1));
                    app.status = format!(
                        "{}: {error}",
                        tr(app.french, "Todoist error", "Erreur Todoist")
                    );
                }
            }
        }
        terminal.draw(|f| draw(f, app))?;
        if event::poll(Duration::from_millis(200))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == crossterm::event::KeyEventKind::Press {
                    if let Some(p) = app.prompt.as_ref() {
                        let is_filter = p.editing.as_deref() == Some("__filter");
                        if is_filter && key.code == KeyCode::Enter {
                            let text = p.fields[0].1.clone();
                            match Filter::parse(&text) {
                                Ok(f) => {
                                    app.filter = f;
                                    app.filter_text = text;
                                    app.prompt = None;
                                    app.selected = 0;
                                    app.board_vertical_offsets.clear();
                                    app.status =
                                        tr(app.french, "Filter applied", "Filtre appliqué").into()
                                }
                                Err(e) => {
                                    app.status = format!(
                                        "{}: {e}",
                                        tr(app.french, "Filter syntax", "Syntaxe du filtre")
                                    )
                                }
                            };
                        } else {
                            app.handle(key)
                        }
                    } else {
                        app.handle(key)
                    }
                }
            }
        }
    }
    Ok(())
}
