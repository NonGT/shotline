//! Preferences: a page per plugin with its keys, the program it runs from, and its models' options
//! for the open film. Everything is a draft until OK.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, RichText};
use serde_json::Value;
use shotline_core::dotenv;
use shotline_core::protocol::{ModelInfo, Op};
use shotline_core::{Format, ModelRef, Task};

use crate::edit::{Action, task_name};
use crate::{Host, PluginInfo, Runs, hint, icon, short, theme};

type Params = BTreeMap<String, BTreeMap<String, toml::Table>>;
type Models = BTreeMap<Task, Option<ModelRef>>;

/// Where a key's value comes from.
#[derive(Clone, PartialEq)]
enum Source {
    File,
    /// The environment wins over the file.
    Environment,
    Missing,
}

struct Key {
    var: String,
    source: Source,
    /// What's in the file.
    saved: String,
    typed: String,
    shown: bool,
    /// Not a secret and not needed, like a base URL.
    optional: bool,
}

impl Key {
    /// What OK would do with it: Some(None) takes it out of the file.
    fn change(&self) -> Option<Option<String>> {
        let t = self.typed.trim();
        (t != self.saved).then(|| Some(t.to_string()).filter(|t| !t.is_empty()))
    }
}

#[derive(Clone)]
enum Check {
    Running,
    Ok(String),
    Failed(String),
}

/// What closing the window left for the app.
#[derive(Default)]
pub(crate) struct Done {
    pub open: bool,
    /// The film's default models and model options that changed, as one step to undo.
    pub film: Vec<Action>,
    pub keys_changed: bool,
    /// Which program a plugin runs from changed, so the plugin list is read again.
    pub plugins_changed: bool,
    /// Every film's model options in config.toml changed.
    pub user_params_changed: bool,
}

pub(crate) struct Prefs {
    file: PathBuf,
    list: Vec<PluginInfo>,
    problems: Vec<String>,
    page: usize,
    /// Which page is open: a plugin's, or one of the film's.
    on: Page,
    /// Film settings: the open film's pages, and no plugins. Preferences otherwise.
    for_film: bool,
    /// The film's default models as opened, and as changed; None with no film open.
    models: Option<(Models, Models)>,
    /// By plugin, in the order it lists them.
    keys: BTreeMap<String, Vec<Key>>,
    /// The film's options as opened, and as changed; None with no film open.
    params: Option<(Params, Params)>,
    /// Every film's options from config.toml, as opened and as changed.
    user_params: (Params, Params),
    /// Every film's agent model, as opened and as changed.
    assistant: (Option<ModelRef>, Option<ModelRef>),
    /// Some(program) keeps it, None lets PATH decide.
    pins: BTreeMap<String, Option<PathBuf>>,
    /// What a text option holds while it's typed, by (plugin, model, key).
    typed: HashMap<(String, String, String), String>,
    checks: Arc<Mutex<HashMap<String, Check>>>,
    note: Option<(String, bool)>,
    user_dir: PathBuf,
    /// The film's limits as opened, and as typed; None with no film open.
    budget: Option<([String; 5], [String; 5])>,
    /// The film's format as opened, and as changed; None with no film open.
    format: Option<(Format, Format)>,
    /// Shots with a take already, which a new format doesn't change.
    made: usize,
    /// OK asked whether to change the format with takes made.
    asking: bool,
    film_currency: String,
    /// The daily limit across all films, as opened and as typed, and its currency.
    daily: (String, String),
    user_currency: String,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Page {
    Plugin,
    /// Every film's daily limit.
    Limits,
    Models,
    Format,
    Options,
    Budget,
    /// Each model's safe mode: every film's in Preferences, this film's in Film settings.
    Safety,
    /// The agent's chat model for every film.
    Agent,
}

/// The film's limits, in the order they're shown: (name, what it stops).
const LIMITS: [(&str, &str); 5] = [
    ("Per job", "one video, voice line or picture"),
    ("Per take", "all the steps of one take together"),
    ("Per chapter", "everything made for one chapter"),
    ("Per day", "everything this film spends in a day"),
    ("Total", "everything this film ever spends"),
];

fn amount(v: Option<f64>) -> String {
    v.map(|v| v.to_string()).unwrap_or_default()
}

/// Empty is no limit.
fn parse_amount(name: &str, t: &str) -> Result<Option<f64>, String> {
    let t = t.trim();
    if t.is_empty() {
        return Ok(None);
    }
    match t.parse::<f64>() {
        Ok(v) if v.is_finite() && v >= 0.0 => Ok(Some(v)),
        _ => Err(format!(
            "{name}: \"{t}\" isn't an amount; leave it empty for no limit"
        )),
    }
}

fn budget_text(b: &shotline_core::ledger::Budgets) -> [String; 5] {
    [b.per_job, b.per_take, b.per_chapter, b.per_day, b.total].map(amount)
}

fn budget_of(t: &[String; 5]) -> Result<shotline_core::ledger::Budgets, String> {
    let v = |i: usize| parse_amount(LIMITS[i].0, &t[i]);
    Ok(shotline_core::ledger::Budgets {
        per_job: v(0)?,
        per_take: v(1)?,
        per_chapter: v(2)?,
        per_day: v(3)?,
        total: v(4)?,
    })
}

/// The labels' column, so the controls line up on its right edge.
const LABEL: f32 = 170.0;

impl Prefs {
    /// Opens at `plugin`'s page, or the first.
    pub fn new(
        user_dir: &Path,
        host: Option<&Arc<dyn Host>>,
        film: Option<(&shotline_core::Config, Format, usize)>,
        plugin: Option<&str>,
    ) -> Prefs {
        let (format, made) = match &film {
            Some((_, f, n)) => (Some((f.clone(), f.clone())), *n),
            None => (None, 0),
        };
        let film = film.map(|(c, ..)| c);
        let for_film = film.is_some();
        let mut p = Prefs {
            file: dotenv::path(user_dir),
            list: vec![],
            problems: vec![],
            page: 0,
            on: if for_film { Page::Format } else { Page::Plugin },
            for_film,
            models: film.map(|c| {
                let m: Models = Task::ALL.iter().map(|t| (*t, c.model_set(*t))).collect();
                (m.clone(), m)
            }),
            keys: BTreeMap::new(),
            params: film.map(|c| (c.params.clone(), c.params.clone())),
            user_params: Default::default(),
            assistant: Default::default(),
            pins: BTreeMap::new(),
            typed: HashMap::new(),
            checks: Arc::default(),
            note: None,
            user_dir: user_dir.to_path_buf(),
            budget: film.map(|c| {
                let t = budget_text(&c.budget);
                (t.clone(), t)
            }),
            format,
            made,
            asking: false,
            film_currency: film.map(|c| c.money.currency.clone()).unwrap_or_default(),
            daily: Default::default(),
            user_currency: String::new(),
        };
        let user = shotline_core::UserConfig::load(user_dir).unwrap_or_default();
        let d = amount(user.budget.per_day);
        p.daily = (d.clone(), d);
        p.user_currency = user.money.currency;
        p.user_params = (user.params.clone(), user.params);
        p.assistant = (user.assistant.clone(), user.assistant);
        p.read(host);
        if let Some(i) = plugin.and_then(|n| p.list.iter().position(|x| x.name == n)) {
            p.page = i;
        }
        p
    }

    /// Opens at one of the film's pages.
    pub fn at(mut self, page: Page) -> Prefs {
        self.on = page;
        self
    }

    /// The format as it would be saved: with the video model picked under Default Models.
    fn format_now(&self) -> Option<Format> {
        let (_, f) = self.format.as_ref()?;
        let mut f = f.clone();
        if let Some((_, m)) = &self.models
            && let Some(Some(v)) = m.get(&Task::Video)
        {
            f.plugin = v.plugin.clone();
            f.model = v.model.clone();
        }
        Some(f)
    }

    fn format_changed(&self) -> bool {
        self.format
            .as_ref()
            .zip(self.format_now())
            .is_some_and(|((was, _), now)| *was != now)
    }

    /// The plugins and the keys as they are now; anything typed goes.
    fn read(&mut self, host: Option<&Arc<dyn Host>>) {
        (self.list, self.problems) = host.map(|h| h.plugins()).unwrap_or_default();
        self.page = self.page.min(self.list.len().saturating_sub(1));
        let file = dotenv::read(&self.file);
        self.keys = self
            .list
            .iter()
            .map(|p| {
                let mut vars: Vec<String> = p
                    .description
                    .as_ref()
                    .map(|d| d.env.clone())
                    .unwrap_or_default();
                for m in &p.missing {
                    if !vars.contains(m) {
                        vars.push(m.clone());
                    }
                }
                let optional: Vec<String> = p
                    .description
                    .as_ref()
                    .map(|d| d.optional_env.clone())
                    .unwrap_or_default();
                let keys = vars
                    .into_iter()
                    .chain(optional.iter().cloned())
                    .map(|var| {
                        let saved = file.iter().find(|(n, _)| *n == var).map(|(_, v)| v.clone());
                        let source = if std::env::var_os(&var).is_some() {
                            Source::Environment
                        } else if saved.is_some() {
                            Source::File
                        } else {
                            Source::Missing
                        };
                        let saved = saved.unwrap_or_default();
                        Key {
                            optional: optional.contains(&var),
                            var,
                            source,
                            typed: saved.clone(),
                            saved,
                            shown: false,
                        }
                    })
                    .collect();
                (p.name.clone(), keys)
            })
            .collect();
    }

    fn dirty(&self) -> bool {
        self.keys.values().flatten().any(|k| k.change().is_some())
            || !self.pins.is_empty()
            || self.params.as_ref().is_some_and(|(was, now)| was != now)
            || self.user_params.0 != self.user_params.1
            || self.assistant.0 != self.assistant.1
            || self.models.as_ref().is_some_and(|(was, now)| was != now)
            || self.budget.as_ref().is_some_and(|(was, now)| was != now)
            || self.format_changed()
            || self.daily.0 != self.daily.1
    }

    /// Writes the keys and the kept programs; the film's options go back to the app.
    fn save(&mut self, host: Option<&Arc<dyn Host>>, done: &mut Done, sure: bool) -> bool {
        // Asked before anything's written.
        if self.format_changed() && self.made > 0 && !sure {
            self.asking = true;
            return false;
        }
        let mut said = vec![];
        let mut failed = None;
        // Checked before anything's written, so a typo doesn't leave half of it saved.
        let budget = match &self.budget {
            Some((was, now)) if was != now => match budget_of(now) {
                Ok(b) => Some(b),
                Err(e) => return self.bad(e),
            },
            _ => None,
        };
        let daily = match parse_amount("Per day, all films", &self.daily.1) {
            Ok(d) => d,
            Err(e) => return self.bad(e),
        };
        if self.daily.0 != self.daily.1 {
            match shotline_core::UserConfig::set_per_day(&self.user_dir, daily) {
                Ok(()) => self.daily.0 = self.daily.1.clone(),
                Err(e) => failed = Some(e.to_string()),
            }
        }
        if self.assistant.0 != self.assistant.1 {
            match shotline_core::UserConfig::set_assistant(
                &self.user_dir,
                self.assistant.1.as_ref(),
            ) {
                Ok(()) => self.assistant.0 = self.assistant.1.clone(),
                Err(e) => failed = Some(e.to_string()),
            }
        }
        if self.user_params.0 != self.user_params.1 {
            for a in param_changes(&self.user_params.0, &self.user_params.1) {
                let Action::Param {
                    plugin,
                    model,
                    key,
                    value,
                } = a
                else {
                    continue;
                };
                match shotline_core::UserConfig::set_param(
                    &self.user_dir,
                    &plugin,
                    &model,
                    &key,
                    value,
                ) {
                    Ok(()) => done.user_params_changed = true,
                    Err(e) => failed = Some(e.to_string()),
                }
            }
            self.user_params.0 = self.user_params.1.clone();
        }
        for k in self.keys.values().flatten() {
            if let Some(value) = k.change() {
                match dotenv::set(&self.file, &k.var, value.as_deref()) {
                    Ok(()) => done.keys_changed = true,
                    Err(e) => failed = Some(e.to_string()),
                }
            }
        }
        if let Some(h) = host {
            for (name, pin) in std::mem::take(&mut self.pins) {
                let r = match &pin {
                    Some(exec) => h.pin(&name, exec),
                    None => h.unpin(&name),
                };
                match r {
                    Ok(m) => said.push(m),
                    Err(e) => failed = Some(e.to_string()),
                }
                done.plugins_changed = true;
            }
        }
        if let Some((was, now)) = &self.models {
            for (t, m) in now {
                if was.get(t) != Some(m) {
                    done.film.push(Action::Model(*t, m.clone()));
                }
            }
        }
        if let Some((was, now)) = &self.params {
            done.film.extend(param_changes(was, now));
        }
        if self.format_changed()
            && let Some(f) = self.format_now()
        {
            done.film.push(Action::Format(f));
        }
        if let Some(b) = budget {
            done.film.push(Action::Budget(b));
        }
        if done.keys_changed || done.plugins_changed {
            self.read(host);
            self.checks.lock().unwrap().clear();
        }
        match failed {
            Some(e) => {
                self.note = Some((e, true));
                false
            }
            None => true,
        }
    }

    /// Writes one plugin's changed keys to .env, so a check uses them. False if it couldn't.
    fn save_keys(&mut self, plugin: &str) -> bool {
        let Some(keys) = self.keys.get_mut(plugin) else {
            return true;
        };
        for k in keys.iter_mut() {
            if let Some(value) = k.change() {
                if let Err(e) = dotenv::set(&self.file, &k.var, value.as_deref()) {
                    self.note = Some((e.to_string(), true));
                    return false;
                }
                k.saved = k.typed.trim().to_string();
                if k.source != Source::Environment {
                    k.source = if k.saved.is_empty() {
                        Source::Missing
                    } else {
                        Source::File
                    };
                }
            }
        }
        true
    }

    fn bad(&mut self, e: String) -> bool {
        self.note = Some((e, true));
        false
    }

    fn check(&self, ctx: &egui::Context, host: Option<Arc<dyn Host>>, plugin: &str) {
        let Some(host) = host else { return };
        self.checks
            .lock()
            .unwrap()
            .insert(plugin.to_string(), Check::Running);
        let (checks, ctx, plugin) = (self.checks.clone(), ctx.clone(), plugin.to_string());
        std::thread::spawn(move || {
            let c = match host.balance(&plugin) {
                Ok(b) => Check::Ok(b),
                Err(e) => Check::Failed(e.to_string()),
            };
            checks.lock().unwrap().insert(plugin, c);
            ctx.request_repaint();
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui, host: Option<Arc<dyn Host>>) -> Done {
        let mut done = Done::default();
        let (mut ok, mut cancel) = (false, false);
        let mut check = None;
        let mut side = Side::None;
        let modal = crate::modal(ui.ctx(), "preferences", |ui| {
            ui.set_width(crate::kit::modal_width(ui.ctx(), 0.8, 720.0, 960.0));
            ui.heading(if self.for_film {
                "Film settings"
            } else {
                "Preferences"
            });
            ui.add_space(8.0);
            let row = ui.horizontal_top(|ui| {
                side = self.side(ui);
                // Drawn after: a separator in a row grows to whatever height it's given.
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .id_salt("page")
                        .max_height(560.0)
                        .min_scrolled_height(560.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for p in &self.problems {
                                ui.label(RichText::new(p).color(theme::FLAG));
                            }
                            match self.on {
                                Page::Models => self.models_page(ui),
                                Page::Format => self.format_page(ui),
                                Page::Options => self.options_page(ui),
                                Page::Budget => self.budget_page(ui),
                                Page::Limits => self.limits_page(ui),
                                Page::Safety => self.safety_page(ui),
                                Page::Agent => self.agent_page(ui),
                                Page::Plugin if self.list.is_empty() => {
                                    hint(ui, "No plugins found.")
                                }
                                Page::Plugin => check = self.page(ui),
                            }
                        });
                });
            });
            let x = row.response.rect.left() + 170.0 + 6.0;
            ui.painter().vline(
                x,
                row.response.rect.y_range(),
                egui::Stroke::new(1.0, theme::LINE),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if let Some((n, bad)) = &self.note {
                    let c = if *bad { theme::FLAG } else { theme::DUST };
                    ui.label(RichText::new(n).color(c));
                }
                (ok, cancel) =
                    crate::kit::footer(ui, "OK", crate::kit::Main::Primary, true, "Cancel");
            });
        });
        // Enter is the question's while it's up.
        ok &= !self.asking;
        match side {
            Side::Again => {
                self.read(host.as_ref());
                done.plugins_changed = true;
            }
            Side::Folder => {
                let dir = self.user_dir.join("plugins");
                let _ = std::fs::create_dir_all(&dir);
                if let Err(e) = crate::reveal(&dir) {
                    self.note = Some((format!("can't show {}: {e}", dir.display()), true));
                }
            }
            Side::None => {}
        }
        if let Some(p) = check {
            // What's typed is what's checked.
            if self.save_keys(&p) {
                done.keys_changed = true;
                self.check(ui.ctx(), host.clone(), &p);
            }
        }
        done.open = true;
        let mut sure = false;
        if self.asking {
            let (go, back) = self.ask_format(ui.ctx());
            if back {
                self.asking = false;
            }
            sure = go;
        }
        if ok || sure {
            self.asking = false;
            done.open = !self.save(host.as_ref(), &mut done, sure);
        } else if cancel {
            done.open = false;
        } else if modal.should_close() {
            // Escape or a click outside shouldn't lose what was changed.
            if self.dirty() {
                self.note = Some((
                    "OK saves the changes; Cancel throws them away".into(),
                    false,
                ));
            } else {
                done.open = false;
            }
        }
        done
    }

    /// The list of pages, a plugin that wants attention marked.
    fn side(&mut self, ui: &mut egui::Ui) -> Side {
        let mut out = Side::None;
        ui.vertical(|ui| {
            ui.set_width(170.0);
            if self.for_film {
                ui.label(RichText::new("This film").small().color(theme::DUST));
                ui.add_space(2.0);
                for (page, name) in [
                    (Page::Format, "Format"),
                    (Page::Models, "Default Models"),
                    (Page::Options, "Model options"),
                    (Page::Safety, "Safe mode"),
                    (Page::Budget, "Budget"),
                ] {
                    if side_item(ui, self.on == page, name).clicked() {
                        self.on = page;
                    }
                }
                return;
            }
            ui.label(RichText::new("Plugins").small().color(theme::DUST));
            ui.add_space(2.0);
            for (i, p) in self.list.iter().enumerate() {
                let trouble = match &p.description {
                    Err(_) => Some("doesn't answer".to_string()),
                    Ok(_) if !p.missing.is_empty() => {
                        Some(format!("needs {}", p.missing.join(", ")))
                    }
                    Ok(_) => None,
                };
                let on = i == self.page && self.on == Page::Plugin;
                let r = side_item(ui, on, &p.name);
                let r = match &trouble {
                    Some(t) => {
                        let at = egui::pos2(r.rect.right() - 10.0, r.rect.center().y);
                        ui.painter().circle_filled(at, 3.5, theme::FLAG);
                        r.on_hover_text(t)
                    }
                    None => r,
                };
                if r.clicked() {
                    self.page = i;
                    self.on = Page::Plugin;
                }
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                if ui
                    .small_button("Check again")
                    .on_hover_text("looks for plugins again, on PATH and in your plugins folder")
                    .clicked()
                {
                    out = Side::Again;
                }
            });
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                if ui
                    .small_button("Open plugins folder")
                    .on_hover_text(format!(
                        "your plugins folder, {}",
                        self.user_dir.join("plugins").display()
                    ))
                    .clicked()
                {
                    out = Side::Folder;
                }
            });
            ui.add_space(12.0);
            ui.label(RichText::new("All films").small().color(theme::DUST));
            ui.add_space(2.0);
            if side_item(ui, self.on == Page::Limits, "Spending limit").clicked() {
                self.on = Page::Limits;
            }
            if side_item(ui, self.on == Page::Safety, "Safe mode").clicked() {
                self.on = Page::Safety;
            }
            if side_item(ui, self.on == Page::Agent, "Agent").clicked() {
                self.on = Page::Agent;
            }
        });
        out
    }

    /// Each model's options for this film, plugin by plugin.
    fn options_page(&mut self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new("Model options")
                .font(theme::section())
                .color(theme::PAPER),
        );
        ui.add_space(8.0);
        let mut any = false;
        for p in &self.list {
            let Ok(d) = &p.description else { continue };
            let with: Vec<&ModelInfo> = d
                .models
                .iter()
                .filter(|m| options(m).next().is_some())
                .collect();
            if with.is_empty() {
                continue;
            }
            any = true;
            group(
                ui,
                &p.name,
                "This film's, saved in its shotline.toml; a shot's own win over them.",
                |ui| {
                    for (i, m) in with.iter().enumerate() {
                        if i > 0 {
                            ui.add_space(8.0);
                        }
                        let params = self.params.as_mut().map(|(_, now)| now);
                        model(ui, &p.name, m, params, &mut self.typed);
                    }
                },
            );
        }
        if !any {
            hint(ui, "No installed model has options to set.");
        }
    }

    /// Which model the film uses for each job, with how each is charged.
    fn models_page(&mut self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new("Default Models")
                .font(theme::section())
                .color(theme::PAPER),
        );
        ui.add_space(8.0);
        let Some((_, now)) = &mut self.models else {
            hint(ui, "Each film picks its own; open one to choose them.");
            return;
        };
        let about = "This film's, saved in its shotline.toml. Where a shot, a voice or a panel \
                     picks its own, that wins; the price shown is a guide, the quote before \
                     anything is spent is what counts.";
        let list = &self.list;
        group(ui, "For each job", about, |ui| {
            for (i, t) in Task::ALL.iter().enumerate() {
                if i > 0 {
                    ui.add_space(10.0);
                }
                let pick = now.get_mut(t).expect("every task");
                task_row(ui, list, *t, pick);
            }
        });
    }

    /// The film's spending limits, and the daily one across all films.
    /// What every shot is made at, unless it says otherwise.
    fn format_page(&mut self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new("Format")
                .font(theme::section())
                .color(theme::PAPER),
        );
        ui.add_space(8.0);
        let video = self.format_now();
        let models: Vec<(String, ModelInfo)> = self
            .list
            .iter()
            .filter_map(|p| p.description.as_ref().ok())
            .flat_map(|d| {
                d.models
                    .iter()
                    .filter(|m| m.op == shotline_core::protocol::Op::VideoGenerate)
                    .map(|m| (d.name.clone(), m.clone()))
            })
            .collect();
        let (Some((_, f)), Some(video)) = (&mut self.format, video) else {
            hint(ui, "Each film has its own; open one to set it.");
            return;
        };
        f.plugin = video.plugin;
        f.model = video.model;
        let about = "This film's, saved in its shotline.toml. A shot that picks its own model, \
                     length or size keeps it.";
        let made = self.made;
        group(ui, "Every shot", about, |ui| {
            crate::format_fields(ui, f, &models, made);
        });
        if let Some((_, m)) = &mut self.models {
            m.insert(Task::Video, Some(ModelRef::new(&f.plugin, &f.model)));
        }
    }

    /// Whether to change the format with takes made: (change, back).
    fn ask_format(&self, ctx: &egui::Context) -> (bool, bool) {
        let (mut go, mut back) = (false, false);
        let n = self.made;
        let f = self.format_now().unwrap_or_default();
        let modal = crate::modal(ctx, "format sure", |ui| {
            ui.set_width(crate::kit::modal_width(ctx, 1.0, 420.0, 420.0));
            ui.heading("Change the whole film's format?");
            ui.add_space(10.0);
            ui.label(
                RichText::new(format!(
                    "New takes of every shot that doesn't pick its own are made at {} {} with {}.",
                    f.aspect, f.resolution, f.model
                ))
                .color(theme::PAPER),
            );
            ui.add_space(6.0);
            hint(
                ui,
                &format!(
                    "{n} shot{} already {} a take; takes keep the shape and size they were made \
                     at, so the cut may mix them.",
                    if n == 1 { "" } else { "s" },
                    if n == 1 { "has" } else { "have" }
                ),
            );
            ui.add_space(14.0);
            (go, back) =
                crate::kit::footer(ui, "Change it", crate::kit::Main::Primary, true, "Back");
        });
        (go, back || modal.should_close())
    }

    fn budget_page(&mut self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new("Budget")
                .font(theme::section())
                .color(theme::PAPER),
        );
        ui.add_space(8.0);
        match &mut self.budget {
            Some((_, now)) => {
                let about = format!(
                    "This film's, saved in its shotline.toml, in {}. A job that would go past \
                     one isn't sent; money held for jobs still running counts. Empty is no limit.",
                    self.film_currency
                );
                let cur = &self.film_currency;
                group(ui, "This film", &about, |ui| {
                    for (i, (name, what)) in LIMITS.iter().enumerate() {
                        amount_row(ui, name, what, &mut now[i], cur);
                    }
                });
            }
            None => hint(ui, "Each film has its own; open one to set them."),
        }
        hint(ui, "The daily limit across all films is in Preferences.");
    }

    fn limits_page(&mut self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new("Spending limit")
                .font(theme::section())
                .color(theme::PAPER),
        );
        ui.add_space(8.0);
        let about = format!(
            "Saved in config.toml in your shotline folder, in {}. Stops spending on every film \
             once a day's total would pass it, since they all draw on the same accounts. Each \
             film's own limits are in its Film settings.",
            self.user_currency
        );
        let (daily, cur) = (&mut self.daily.1, &self.user_currency);
        group(ui, "All films", &about, |ui| {
            amount_row(
                ui,
                "Per day, all films",
                "everything every film spends in a day",
                daily,
                cur,
            );
        });
    }

    /// The agent's chat model for every film.
    fn agent_page(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(icon::SPARKLE)
                    .font(theme::icon(20.0))
                    .color(theme::GRAPHITE),
            );
            ui.label(
                RichText::new("Agent")
                    .font(theme::section())
                    .color(theme::PAPER),
            );
        });
        ui.add_space(8.0);
        let list = &self.list;
        let pick = &mut self.assistant.1;
        group(
            ui,
            "Chat model",
            "Every film's, saved in config.toml in your shotline folder; a film can pick its own \
             under Film settings, Default Models. Only models that can call tools are listed. \
             Its rounds of chat are paid as they go, usually a fraction of a cent each, and go \
             in the film's ledger.",
            |ui| task_row(ui, list, Task::Assistant, pick),
        );
        let keyless: Vec<&str> = self
            .list
            .iter()
            .filter(|p| {
                !p.missing.is_empty()
                    && p.description.as_ref().is_ok_and(|d| {
                        d.models
                            .iter()
                            .any(|m| m.op == shotline_core::protocol::Op::TextChat)
                    })
            })
            .map(|p| p.name.as_str())
            .collect();
        if !keyless.is_empty() {
            hint(
                ui,
                &format!(
                    "{} needs a key first, on its page under Plugins.",
                    keyless.join(", ")
                ),
            );
        }
        group(
            ui,
            "What it does",
            "It works with the same tools as `shotline mcp`: reads and changes the story, \
             elements, shots and the cut. Anything that costs more than its own chat (pictures, \
             takes, recorded lines) only gets priced, and waits in the panel for you to click \
             Spend. Each ask is one step to undo.",
            |_| {},
        );
    }

    /// A switch for each model's safe mode, plugin by plugin.
    fn safety_page(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(icon::SHIELD)
                    .font(theme::icon(20.0))
                    .color(theme::GRAPHITE),
            );
            ui.label(
                RichText::new("Safe mode")
                    .font(theme::section())
                    .color(theme::PAPER),
            );
        });
        ui.add_space(8.0);
        let film = self.params.is_some();
        let mut any = false;
        for p in &self.list {
            let Ok(d) = &p.description else { continue };
            let with: Vec<(&ModelInfo, &String, &Value)> = d
                .models
                .iter()
                .filter_map(|m| safety(m).map(|(k, s)| (m, k, s)))
                .collect();
            if with.is_empty() {
                continue;
            }
            any = true;
            let about = if film {
                "This film's, saved in its shotline.toml. Where it's not set, the film uses \
                 what Preferences sets for every film."
            } else {
                "Every film's, saved in config.toml in your shotline folder. A film can set its \
                 own in Film settings."
            };
            let user = &self.user_params.0;
            let mine = match &mut self.params {
                Some((_, now)) => now,
                None => &mut self.user_params.1,
            };
            group(ui, &p.name, about, |ui| {
                for (i, (m, key, s)) in with.iter().enumerate() {
                    if i > 0 {
                        ui.add_space(6.0);
                    }
                    let under = film.then(|| get(user, &p.name, &m.id, key)).flatten();
                    safety_row(ui, &p.name, m, key, s, mine, under);
                }
            });
        }
        if !any {
            hint(ui, "No installed model has a safe mode to turn off.");
        }
    }

    /// The open plugin's page. Returns a plugin to check the key of.
    fn page(&mut self, ui: &mut egui::Ui) -> Option<String> {
        let p = &self.list[self.page];
        let mut check = None;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(&p.name)
                    .font(theme::section())
                    .color(theme::PAPER),
            );
            if let Ok(d) = &p.description {
                ui.label(RichText::new(&d.version).small().color(theme::DUST));
            }
            if !p.missing.is_empty() {
                ui.label(
                    RichText::new(format!("needs {}", p.missing.join(", "))).color(theme::FLAG),
                );
            }
        });
        ui.add_space(8.0);
        let keys = self.keys.get_mut(&p.name).filter(|k| !k.is_empty());
        if let Some(keys) = keys {
            let checks = self.checks.lock().unwrap().clone();
            group(
                ui,
                "Keys",
                &format!(
                    "Yours, for every film. Kept in {}, where the CLI reads them too; one set in \
                     the environment wins.",
                    self.file.display()
                ),
                |ui| {
                    for k in keys.iter_mut() {
                        key_row(ui, k);
                    }
                    ui.horizontal(|ui| {
                        ui.add_space(LABEL + ui.spacing().item_spacing.x);
                        let changed = keys.iter().any(|k| k.change().is_some());
                        let ready = keys
                            .iter()
                            .all(|k| k.source == Source::Environment || !k.typed.trim().is_empty());
                        let running = matches!(checks.get(&p.name), Some(Check::Running));
                        let (text, about) = if changed {
                            (
                                "Save and check",
                                "saves the key to .env now, then asks the provider for the \
                                 account's balance; free",
                            )
                        } else {
                            ("Check", "asks the provider for the account's balance; free")
                        };
                        if ui
                            .add_enabled(ready && !running, egui::Button::new(text))
                            .on_hover_text(about)
                            .on_disabled_hover_text("paste the key first")
                            .clicked()
                        {
                            check = Some(p.name.clone());
                        }
                        match checks.get(&p.name) {
                            Some(Check::Running) => {
                                ui.spinner();
                            }
                            Some(Check::Ok(b)) => {
                                ui.label(
                                    RichText::new(format!("works: {b}")).color(theme::GRAPHITE),
                                );
                            }
                            Some(Check::Failed(e)) => {
                                ui.label(RichText::new(short(e, 60)).color(theme::FLAG))
                                    .on_hover_text(e);
                            }
                            None => {}
                        }
                    });
                },
            );
        }
        group(
            ui,
            "Program",
            "Found in your plugins folder or on PATH; the first one on PATH is used unless you \
             pick another.",
            |ui| program(ui, p, &mut self.pins),
        );
        match &p.description {
            Err(e) => {
                ui.label(RichText::new(format!("doesn't answer: {e}")).color(theme::FLAG));
            }
            Ok(d) if !d.models.is_empty() => {
                let about = if self.params.is_some() {
                    "This film's options, saved in its shotline.toml; a shot's own win over them."
                } else {
                    "Each film keeps its own options, in Film settings."
                };
                group(ui, "Models", about, |ui| {
                    for (i, m) in d.models.iter().enumerate() {
                        if i > 0 {
                            ui.add_space(8.0);
                        }
                        let params = self.params.as_mut().map(|(_, now)| now);
                        model(ui, &p.name, m, params, &mut self.typed);
                    }
                });
            }
            Ok(_) => {}
        }
        check
    }
}

/// Each option that differs, as an action taking it to what it is now.
fn param_changes(was: &Params, now: &Params) -> Vec<Action> {
    let mut seen = std::collections::BTreeSet::new();
    for p in [was, now] {
        for (plugin, models) in p {
            for (model, t) in models {
                for key in t.keys() {
                    seen.insert((plugin.clone(), model.clone(), key.clone()));
                }
            }
        }
    }
    seen.into_iter()
        .filter_map(|(plugin, model, key)| {
            let value = get(now, &plugin, &model, &key);
            (get(was, &plugin, &model, &key) != value).then_some(Action::Param {
                plugin,
                model,
                key,
                value,
            })
        })
        .collect()
}

fn get(p: &Params, plugin: &str, model: &str, key: &str) -> Option<toml::Value> {
    p.get(plugin)
        .and_then(|x| x.get(model))
        .and_then(|t| t.get(key))
        .cloned()
}

fn set(p: &mut Params, plugin: &str, model: &str, key: &str, v: Option<toml::Value>) {
    let models = p.entry(plugin.to_string()).or_default();
    let t = models.entry(model.to_string()).or_default();
    match v {
        Some(v) => {
            t.insert(key.to_string(), v);
        }
        None => {
            t.remove(key);
        }
    }
    if t.is_empty() {
        models.remove(model);
    }
    if models.is_empty() {
        p.remove(plugin);
    }
}

/// A model's options, but not its safe mode, which has its own page.
fn options(m: &ModelInfo) -> impl Iterator<Item = (&String, &Value)> {
    m.params_schema
        .as_ref()
        .and_then(|s| s.get("properties"))
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, s)| !is_safety(s))
}

fn is_safety(s: &Value) -> bool {
    s.get("x-safety").and_then(Value::as_bool) == Some(true)
        && s.get("type").and_then(Value::as_str) == Some("boolean")
}

/// The option a plugin marked as the model's safe mode, if any.
fn safety(m: &ModelInfo) -> Option<(&String, &Value)> {
    m.params_schema
        .as_ref()?
        .get("properties")?
        .as_object()?
        .iter()
        .find(|(_, s)| is_safety(s))
}

/// One model's safe mode switch. `under` is every film's, where this is a film's.
fn safety_row(
    ui: &mut egui::Ui,
    plugin: &str,
    m: &ModelInfo,
    key: &str,
    s: &Value,
    mine: &mut Params,
    under: Option<toml::Value>,
) {
    let set_here = get(mine, plugin, &m.id, key);
    let default = s.get("default").and_then(Value::as_bool).unwrap_or(true);
    let (value, from) = match (&set_here, &under) {
        (Some(v), _) => (v.as_bool().unwrap_or(default), None),
        (None, Some(v)) => (v.as_bool().unwrap_or(default), Some("as every film")),
        (None, None) => (default, Some("default")),
    };
    let mut put = None;
    let h = 26.0;
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), h),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.add(egui::Label::new(RichText::new(&m.id).color(theme::PAPER)).truncate())
                .on_hover_text(s.get("description").and_then(Value::as_str).unwrap_or(""));
            ui.label(RichText::new(m.op.to_string()).small().color(theme::DUST));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut on = value;
                let name = format!("Safe mode for {}", m.id);
                if crate::kit::switch(ui, &mut on, &name).changed() {
                    put = Some(Some(on.into()));
                }
                ui.add_space(4.0);
                let (word, c) = if value {
                    ("On", theme::GO)
                } else {
                    ("Off", theme::WARN)
                };
                crate::kit::chip(ui, word, c, 40.0);
                match from {
                    Some(f) => {
                        ui.label(RichText::new(f).small().color(theme::DUST));
                    }
                    None => {
                        let back = if under.is_some() {
                            "Use every film's"
                        } else {
                            "Use default"
                        };
                        if ui
                            .small_button(back)
                            .on_hover_text("stop setting it here")
                            .clicked()
                        {
                            put = Some(None);
                        }
                    }
                }
            });
        },
    );
    if let Some(v) = put {
        set(mine, plugin, &m.id, key, v);
    }
}

/// What the side list asked for besides a page.
enum Side {
    None,
    Again,
    Folder,
}

/// A titled box of settings.
fn group(ui: &mut egui::Ui, title: &str, about: &str, body: impl FnOnce(&mut egui::Ui)) {
    ui.label(
        RichText::new(title)
            .family(egui::FontFamily::Name(theme::SEMIBOLD.into()))
            .color(theme::PAPER),
    );
    ui.add_space(2.0);
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, theme::LINE))
        .corner_radius(theme::R_ROW)
        .inner_margin(10)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(about).small().color(theme::DUST));
            ui.add_space(6.0);
            body(ui);
        });
    ui.add_space(14.0);
}

/// A label in the left column, against its control's edge.
fn label(ui: &mut egui::Ui, text: &str, about: &str) -> egui::Response {
    let h = ui.spacing().interact_size.y;
    ui.allocate_ui_with_layout(
        egui::vec2(LABEL, h),
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| {
            ui.set_min_size(egui::vec2(LABEL, h));
            let r = ui.add(egui::Label::new(RichText::new(text).color(theme::GRAPHITE)).truncate());
            if about.is_empty() {
                r
            } else {
                r.on_hover_text(about)
            }
        },
    )
    .inner
}

/// A limit: its name, a box for the amount, and the currency.
fn amount_row(ui: &mut egui::Ui, name: &str, what: &str, text: &mut String, currency: &str) {
    ui.horizontal(|ui| {
        let l = label(ui, name, what);
        ui.add(
            egui::TextEdit::singleline(text)
                .desired_width(90.0)
                .hint_text("no limit"),
        )
        .labelled_by(l.id);
        ui.label(RichText::new(currency).color(theme::GRAPHITE));
        ui.label(RichText::new(what).small().color(theme::DUST));
    });
}

/// One key: its name, a hidden box to type it, and where it's set now. One set in the shell
/// wins over .env, so it's shown as that and can't be typed over here.
fn key_row(ui: &mut egui::Ui, k: &mut Key) {
    ui.horizontal(|ui| {
        label(ui, &k.var, "");
        if k.source == Source::Environment {
            ui.label(RichText::new(format!("set by ${} in your shell", k.var)).color(theme::PAPER))
                .on_hover_text("it wins over .env; unset it there to keep one here instead");
            return;
        }
        let hint = if k.optional {
            "optional"
        } else {
            "paste the key"
        };
        let field = ui.add(
            egui::TextEdit::singleline(&mut k.typed)
                .password(!k.shown && !k.optional)
                .hint_text(RichText::new(hint).color(theme::DUST))
                .desired_width(300.0),
        );
        field.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, &k.var));
        if !k.optional && ui.button(if k.shown { "Hide" } else { "Show" }).clicked() {
            k.shown = !k.shown;
        }
        if ui
            .add_enabled_ui(!k.typed.is_empty(), |ui| {
                crate::kit::danger_button(ui, "Remove")
            })
            .inner
            .on_hover_text("take it out of .env")
            .clicked()
        {
            k.typed.clear();
        }
        let (state, color) = match (k.change(), &k.source) {
            (Some(Some(_)), _) => ("saved on OK", theme::PAPER),
            (Some(None), _) => ("taken out on OK", theme::PAPER),
            (None, Source::File) => ("in .env", theme::GRAPHITE),
            (None, Source::Environment) => ("from the environment", theme::GRAPHITE),
            (None, Source::Missing) if k.optional => ("not set", theme::GRAPHITE),
            (None, Source::Missing) => ("not set", theme::FLAG),
        };
        ui.label(RichText::new(state).small().color(color));
    });
}

/// Where the plugin runs from: built in, its own folder, or a pick between the first one on PATH
/// and each copy found, kept in the plugins folder on OK.
fn program(ui: &mut egui::Ui, p: &PluginInfo, pins: &mut BTreeMap<String, Option<PathBuf>>) {
    let fixed = match &p.runs {
        Runs::Builtin => Some("built into shotline".to_string()),
        Runs::Folder(d) => Some(d.display().to_string()),
        _ => None,
    };
    if let Some(place) = fixed {
        ui.horizontal(|ui| {
            label(ui, "Runs from", "");
            ui.label(RichText::new(place).color(theme::PAPER));
        });
        return;
    }
    // Every copy known: the one used now, then the ones skipped.
    let mut copies: Vec<PathBuf> = match &p.runs {
        Runs::Path(e) | Runs::Pinned(e) => vec![e.clone()],
        _ => vec![],
    };
    copies.extend(p.skipped.iter().cloned());
    let saved: Option<PathBuf> = match &p.runs {
        Runs::Pinned(e) => Some(e.clone()),
        _ => None,
    };
    let now = pins.get(&p.name).cloned().unwrap_or_else(|| saved.clone());
    let first = match &p.runs {
        Runs::Path(e) => format!("First on PATH ({})", e.display()),
        _ => "First on PATH".to_string(),
    };
    let shown = match &now {
        Some(e) => e.display().to_string(),
        None => first.clone(),
    };
    let mut pick = now.clone();
    ui.horizontal(|ui| {
        let l = label(ui, "Runs from", "");
        egui::ComboBox::from_id_salt(("runs from", &p.name))
            .selected_text(shown)
            .width(ui.available_width().min(460.0))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut pick, None, &first);
                for c in &copies {
                    ui.selectable_value(&mut pick, Some(c.clone()), c.display().to_string());
                }
            })
            .response
            .on_hover_text("a pick is kept in your plugins folder, so it's used whatever PATH says")
            .labelled_by(l.id);
    });
    if pick != now {
        if pick == saved {
            pins.remove(&p.name);
        } else {
            pins.insert(p.name.clone(), pick);
        }
    }
    if pins.contains_key(&p.name) {
        ui.horizontal(|ui| {
            ui.add_space(LABEL + ui.spacing().item_spacing.x);
            ui.label(RichText::new("changes on OK").small().color(theme::PAPER));
        });
    }
}

/// A model, and its options when there's a film to set them in.
fn model(
    ui: &mut egui::Ui,
    plugin: &str,
    m: &ModelInfo,
    params: Option<&mut Params>,
    typed: &mut HashMap<(String, String, String), String>,
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(&m.id).color(theme::PAPER));
        ui.label(RichText::new(m.op.to_string()).small().color(theme::DUST));
    });
    let Some(params) = params else {
        return;
    };
    for (key, s) in options(m) {
        let saved = params.get(plugin).and_then(|x| x.get(&m.id));
        let now = saved.and_then(|t| t.get(key)).cloned();
        let title = s.get("title").and_then(Value::as_str).unwrap_or(key);
        let about = s.get("description").and_then(Value::as_str).unwrap_or("");
        let mut put = None;
        ui.horizontal(|ui| {
            label(ui, title, about);
            let id = (plugin.to_string(), m.id.clone(), key.clone());
            control(
                ui,
                &format!("{title} for {}", m.id),
                s,
                now.as_ref(),
                typed,
                id,
                &mut |v| put = Some(v),
            );
            if now.is_some() {
                if ui
                    .small_button("Use default")
                    .on_hover_text("go back to the provider's default")
                    .clicked()
                {
                    put = Some(None);
                }
            } else {
                ui.label(RichText::new("default").small().color(theme::DUST));
            }
        });
        if let Some(v) = put {
            set(params, plugin, &m.id, key, v);
        }
    }
}

/// The input for one option, by its schema: a tick box, a list, or a box to type in.
fn control(
    ui: &mut egui::Ui,
    name: &str,
    s: &Value,
    now: Option<&toml::Value>,
    typed: &mut HashMap<(String, String, String), String>,
    id: (String, String, String),
    put: &mut impl FnMut(Option<toml::Value>),
) {
    let default = s.get("default");
    let kind = s.get("type").and_then(Value::as_str).unwrap_or("string");
    if let Some(choices) = s.get("enum").and_then(Value::as_array) {
        let shown = |v: &Value| {
            v.as_str()
                .map(String::from)
                .unwrap_or_else(|| v.to_string())
        };
        let current = now
            .map(|v| {
                v.as_str()
                    .map(String::from)
                    .unwrap_or_else(|| v.to_string())
            })
            .or_else(|| default.map(shown))
            .unwrap_or_default();
        let r = egui::ComboBox::from_id_salt(&id)
            .selected_text(&current)
            .width(160.0)
            .show_ui(ui, |ui| {
                for c in choices {
                    let text = shown(c);
                    if ui.selectable_label(text == current, &text).clicked() && text != current {
                        put(toml::Value::try_from(c.clone()).ok());
                    }
                }
            });
        r.response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, true, name));
        return;
    }
    if kind == "boolean" {
        let mut on = now
            .and_then(toml::Value::as_bool)
            .or_else(|| default.and_then(Value::as_bool))
            .unwrap_or(false);
        let r = ui.checkbox(&mut on, "");
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, name));
        if r.changed() {
            put(Some(on.into()));
        }
        return;
    }
    let saved = now
        .map(|v| {
            v.as_str()
                .map(String::from)
                .unwrap_or_else(|| v.to_string())
        })
        .unwrap_or_default();
    let text = typed.entry(id.clone()).or_insert_with(|| saved.clone());
    let hint_text = default.map(|d| d.to_string()).unwrap_or_default();
    let r = ui.add(
        egui::TextEdit::singleline(text)
            .hint_text(RichText::new(hint_text).color(theme::DUST))
            .desired_width(240.0),
    );
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, name));
    if r.lost_focus() && *text != saved {
        let t = text.trim();
        let v = if t.is_empty() {
            None
        } else if kind == "number" || kind == "integer" {
            match t.parse::<f64>() {
                Ok(n) if kind == "integer" => Some((n as i64).into()),
                Ok(n) => Some(n.into()),
                // Back to what it was; nothing to change.
                Err(_) => {
                    *text = saved;
                    return;
                }
            }
        } else {
            Some(t.into())
        };
        put(v);
    }
    if !r.has_focus() && *text != saved && !r.lost_focus() {
        // Changed from elsewhere, e.g. Use default.
        *text = saved;
    }
}

/// An entry in the list of pages.
fn side_item(ui: &mut egui::Ui, on: bool, name: &str) -> egui::Response {
    let mut text = RichText::new(name);
    if on {
        text = text.color(theme::PAPER);
    }
    ui.add(egui::Button::selectable(on, text).min_size(egui::vec2(170.0, 24.0)))
}

/// What a job is for, shown under its name.
fn task_about(t: Task) -> &'static str {
    match t {
        Task::Translate => "puts what's typed into English, e.g. the tick box under a prompt",
        Task::Draft => "writes a shot's prompt from its plot",
        Task::Voice => {
            "speaks the lines of a voice on this plugin that names no model, and is what a new \
             voice starts on"
        }
        Task::Image => "anchors, a shot's pictures and storyboard frames",
        Task::Video => "a shot's takes, unless the shot picks its own model",
        Task::LipSync => "the lip-synced recipe, after the video is made",
        Task::Assistant => "the agent's chat model; it needs one that can call tools",
    }
}

/// What leaving it unset means.
fn task_none(t: Task) -> String {
    match t {
        Task::Translate => "same as drafting".into(),
        Task::Voice => "none, each voice names its own".into(),
        Task::Assistant => "as in Preferences, Agent".into(),
        Task::LipSync => format!(
            "built in: {} · {}",
            shotline_core::LIPSYNC.0,
            shotline_core::LIPSYNC.1
        ),
        _ => "none".into(),
    }
}

/// One job: the label on the left, the model list, and how the picked one is charged.
/// For chat models, whether they can look at pictures attached for the agent.
fn sees(m: &ModelInfo) -> &'static str {
    match (m.op == Op::TextChat, m.images) {
        (true, true) => " · sees pictures",
        (true, false) => " · can't see pictures",
        _ => "",
    }
}

fn task_row(ui: &mut egui::Ui, list: &[PluginInfo], t: Task, pick: &mut Option<ModelRef>) {
    let name = {
        let n = task_name(t);
        let mut c = n.chars();
        c.next()
            .map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
    };
    let models: Vec<(&PluginInfo, &ModelInfo)> = list
        .iter()
        .filter_map(|p| p.description.as_ref().ok().map(|d| (p, d)))
        .flat_map(|(p, d)| {
            d.models
                .iter()
                .filter(|m| m.op == t.op())
                .map(move |m| (p, m))
        })
        .collect();
    let found = pick.as_ref().and_then(|m| {
        models
            .iter()
            .find(|(p, x)| p.name == m.plugin && x.id == m.model)
    });
    let none = t.optional() || t == Task::LipSync;
    let shown = match (pick.as_ref(), found) {
        (None, _) => task_none(t),
        (Some(m), Some(_)) => format!("{} · {}", m.plugin, m.model),
        (Some(m), None) => format!("{} · {} (not installed)", m.plugin, m.model),
    };
    ui.horizontal(|ui| {
        label(ui, &name, task_about(t));
        let r = egui::ComboBox::from_id_salt(("default model", t as u8))
            .selected_text(&shown)
            .width(380.0)
            .height(420.0)
            .show_ui(ui, |ui| {
                ui.set_min_width(420.0);
                if none && ui.selectable_label(pick.is_none(), task_none(t)).clicked() {
                    *pick = None;
                }
                for (p, m) in &models {
                    let on = pick
                        .as_ref()
                        .is_some_and(|x| x.plugin == p.name && x.model == m.id);
                    let mut job = egui::text::LayoutJob::default();
                    let style = ui.style();
                    RichText::new(format!("{} · {}", p.name, m.id))
                        .color(theme::PAPER)
                        .append_to(
                            &mut job,
                            style,
                            egui::FontSelection::Default,
                            egui::Align::Min,
                        );
                    RichText::new(format!("\n{}{}", price_of(m), sees(m)))
                        .small()
                        .color(theme::DUST)
                        .append_to(
                            &mut job,
                            style,
                            egui::FontSelection::Default,
                            egui::Align::Min,
                        );
                    if ui.selectable_label(on, job).clicked() {
                        *pick = Some(ModelRef::new(&p.name, &m.id));
                    }
                }
                if models.is_empty() {
                    ui.weak(format!("no installed plugin does {}", t.op()));
                }
            });
        r.response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, true, &name));
    });
    // How it's charged, and anything in the way of using it.
    let mut notes = vec![];
    match found {
        Some((p, m)) => {
            notes.push((format!("{}{}", price_of(m), sees(m)), theme::GRAPHITE));
            if !p.missing.is_empty() {
                notes.push((format!("needs {}", p.missing.join(", ")), theme::FLAG));
            }
        }
        None if pick.is_some() => notes.push((
            "its plugin isn't installed, so this won't work".into(),
            theme::FLAG,
        )),
        None => {}
    }
    if notes.is_empty() {
        return;
    }
    ui.horizontal(|ui| {
        ui.add_space(LABEL + ui.spacing().item_spacing.x);
        ui.vertical(|ui| {
            for (n, c) in notes {
                ui.label(RichText::new(n).small().color(c));
            }
        });
    });
}

fn price_of(m: &ModelInfo) -> &str {
    m.price
        .as_deref()
        .unwrap_or("the plugin doesn't say; see the quote")
}
