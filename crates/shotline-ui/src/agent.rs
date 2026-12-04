//! The agent panel: ask the co-director for something and watch it work. Its chat rounds are
//! paid as they go; anything that spends more waits on a card for a click. The conversation is
//! kept in the film's cache, so it carries on after the app closes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use eframe::egui::{self, RichText};
use serde::{Deserialize, Serialize};
use shotline_core::ModelRef;
use shotline_core::protocol::{Message, Op, Role, Tool};
use shotline_tools::Plan;
use shotline_tools::agent::{Agent, Event, Hands};

use crate::edit::{Action, Snapshot};
use crate::{App, Host, icon, kit, theme};

/// The log and the conversation are only ever pushed to, so one left by a panic is still fine.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where the conversation is kept, and where attached pictures are copied to.
const CHAT: &str = ".shotline/cache/chat.json";
const ATTACHED: &str = ".shotline/cache/attached";
/// Pictures one ask can carry.
const MOST_PICTURES: usize = 8;
const PICTURE_EXTS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];

/// One line of the conversation as the panel shows it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Entry {
    Asked {
        text: String,
        #[serde(default)]
        images: Vec<PathBuf>,
    },
    Said(String),
    Step {
        about: String,
        call: String,
        state: Step,
    },
    /// Something that spends, waiting on the person.
    Price {
        about: String,
        price: String,
        plan: Plan,
        state: Spend,
    },
    /// The rounds of one ask and what they came to, added up as they go.
    Rounds {
        n: usize,
        cost: String,
    },
    Stopped(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Step {
    Running,
    Ok,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Spend {
    Waiting,
    Spending,
    Spent(String),
    Failed(String),
    Passed,
}

/// The panel's state, kept by the app.
#[derive(Default)]
pub(crate) struct Panel {
    pub open: bool,
    input: String,
    agent: Arc<Mutex<Agent>>,
    log: Arc<Mutex<Vec<Entry>>>,
    run: Option<Run>,
    /// What the person spent from a card since the last ask, told to the agent with the next.
    told: Arc<Mutex<Vec<String>>>,
    /// Pictures to go with the next ask, where they are now.
    attached: Vec<PathBuf>,
    /// The kept conversation has been read in.
    loaded: bool,
    /// Something changed that should be kept.
    changed: Arc<AtomicBool>,
}

/// The conversation as kept in the film.
#[derive(Default, Serialize, Deserialize)]
struct Kept {
    messages: Vec<Message>,
    log: Vec<Entry>,
    #[serde(default)]
    told: Vec<String>,
}

/// A kept log as it can be shown: nothing is running any more.
fn settle(log: &mut [Entry]) {
    for e in log {
        match e {
            Entry::Step { state, .. } if *state == Step::Running => {
                *state = Step::Failed("the app closed before it finished".into());
            }
            Entry::Price { state, .. } if *state == Spend::Spending => {
                *state = Spend::Failed(
                    "the app closed while this was spending; see the shot's takes".into(),
                );
            }
            _ => {}
        }
    }
}

pub(crate) fn is_picture(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| PICTURE_EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Copies pictures into the film's cache, numbered so none overwrites another. Returns their
/// paths relative to the film.
fn copy_in(root: &Path, pictures: &[PathBuf]) -> std::io::Result<Vec<String>> {
    let dir = root.join(ATTACHED);
    std::fs::create_dir_all(&dir)?;
    let mut n = std::fs::read_dir(&dir)?.count();
    let mut out = vec![];
    for p in pictures {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().replace(' ', "-"))
            .unwrap_or_else(|| "picture.png".into());
        let rel = loop {
            n += 1;
            let rel = format!("{ATTACHED}/{n:03}-{name}");
            if !root.join(&rel).exists() {
                break rel;
            }
        };
        std::fs::copy(p, root.join(&rel))?;
        out.push(rel);
    }
    Ok(out)
}

struct Run {
    ask: String,
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    before: Snapshot,
}

impl Panel {
    pub(crate) fn running(&self) -> bool {
        self.run.is_some()
    }

    pub(crate) fn log(&self) -> Vec<Entry> {
        lock(&self.log).clone()
    }
}

/// The agent's hands in the app: the host, on the open film.
struct InApp {
    host: Arc<dyn Host>,
    film: PathBuf,
    model: ModelRef,
}

impl Hands for InApp {
    fn chat(&self, messages: &[Message], tools: &[Tool]) -> Result<(Message, String), String> {
        self.host
            .chat(
                &self.film,
                &self.model.plugin,
                &self.model.model,
                messages,
                tools,
            )
            .map_err(|e| format!("{e:#}"))
    }

    fn run(&self, plan: &Plan) -> (bool, String) {
        let Plan::Run { args, spend } = plan else {
            return (false, "the film is open already".into());
        };
        self.host
            .tool(&self.film, args, *spend)
            .unwrap_or_else(|e| (false, format!("{e:#}")))
    }
}

/// "0.002 USD" and "0.003 USD" make "0.005 USD"; anything else keeps the last one said.
fn add_cost(was: &str, more: &str) -> String {
    let split = |s: &str| {
        let (n, unit) = s.trim().split_once(' ')?;
        Some((n.parse::<f64>().ok()?, unit.to_string()))
    };
    match (split(was), split(more)) {
        (Some((a, u)), Some((b, v))) if u == v => {
            let sum = a + b;
            let shown = format!("{sum:.4}");
            let shown = shown.trim_end_matches('0').trim_end_matches('.');
            format!("{shown} {u}")
        }
        (None, _) if was.is_empty() => more.to_string(),
        _ => more.to_string(),
    }
}

fn apply(log: &mut Vec<Entry>, e: Event) {
    match e {
        Event::Cost(c) => {
            if let Some(Entry::Rounds { n, cost }) = log
                .iter_mut()
                .rev()
                .take_while(|x| !matches!(x, Entry::Asked { .. }))
                .find(|x| matches!(x, Entry::Rounds { .. }))
            {
                *n += 1;
                *cost = add_cost(cost, &c);
            } else {
                log.push(Entry::Rounds { n: 1, cost: c });
            }
        }
        Event::Said(t) => log.push(Entry::Said(t)),
        Event::Doing { about, call } => log.push(Entry::Step {
            about,
            call: call.id,
            state: Step::Running,
        }),
        Event::Done { call, ok, out } => {
            for x in log.iter_mut().rev() {
                if let Entry::Step { call: c, state, .. } = x
                    && *c == call
                {
                    *state = if ok { Step::Ok } else { Step::Failed(out) };
                    break;
                }
            }
        }
        Event::Price { about, price, plan } => log.push(Entry::Price {
            about,
            price,
            plan,
            state: Spend::Waiting,
        }),
        Event::Stopped(why) => log.push(Entry::Stopped(why)),
    }
    // The rounds line stays last of its ask, under what was done.
    let start = log
        .iter()
        .rposition(|x| matches!(x, Entry::Asked { .. }))
        .unwrap_or(0);
    if let Some(i) = log[start..]
        .iter()
        .position(|x| matches!(x, Entry::Rounds { .. }))
    {
        let r = log.remove(start + i);
        log.push(r);
    }
}

impl App {
    /// The model the agent talks with: the film's, or every film's from Preferences.
    pub(crate) fn agent_model(&self) -> Option<ModelRef> {
        self.project
            .config
            .model_set(shotline_core::Task::Assistant)
            .or_else(|| {
                shotline_core::UserConfig::load(&self.user_dir)
                    .ok()
                    .and_then(|u| u.assistant)
            })
    }

    /// Whether the agent's model can see pictures, as its plugin says.
    fn agent_sees(&self, m: &ModelRef) -> bool {
        self.plugins
            .iter()
            .filter(|d| d.name == m.plugin)
            .flat_map(|d| &d.models)
            .any(|i| i.id == m.model && i.op == Op::TextChat && i.images)
    }

    /// Reads the kept conversation in, once.
    fn load_chat(&mut self) {
        if self.agent.loaded {
            return;
        }
        self.agent.loaded = true;
        let Ok(text) = std::fs::read_to_string(self.project.root.join(CHAT)) else {
            return;
        };
        let Ok(mut k) = serde_json::from_str::<Kept>(&text) else {
            return;
        };
        settle(&mut k.log);
        *lock(&self.agent.agent) = Agent::resume(k.messages);
        *lock(&self.agent.log) = k.log;
        *lock(&self.agent.told) = k.told;
    }

    /// Keeps the conversation, when something changed and nothing is running.
    fn save_chat(&mut self) {
        if self.agent.run.is_some() || !self.agent.changed.swap(false, Ordering::Relaxed) {
            return;
        }
        let file = self.project.root.join(CHAT);
        let k = Kept {
            messages: lock(&self.agent.agent).kept().to_vec(),
            log: lock(&self.agent.log).clone(),
            told: lock(&self.agent.told).clone(),
        };
        let wrote = file
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|_| std::fs::write(&file, serde_json::to_vec(&k).unwrap_or_default()));
        if let Err(e) = wrote {
            eprintln!(
                "can't keep the agent's conversation in {}: {e}",
                file.display()
            );
        }
    }

    /// Adds a picture to go with the next ask.
    pub(crate) fn attach(&mut self, p: PathBuf) {
        if is_picture(&p)
            && !self.agent.attached.contains(&p)
            && self.agent.attached.len() < MOST_PICTURES
        {
            self.agent.attached.push(p);
        }
    }

    /// Sends what's typed, and any pictures, to the agent, on a thread.
    pub(crate) fn ask_agent(&mut self, ctx: &egui::Context) {
        self.load_chat();
        let text = self.agent.input.trim().to_string();
        if (text.is_empty() && self.agent.attached.is_empty()) || self.agent.run.is_some() {
            return;
        }
        let (Some(host), Some(model)) = (self.host.clone(), self.agent_model()) else {
            return;
        };
        let root = self.project.root.clone();
        let copied = match copy_in(&root, &self.agent.attached) {
            Ok(c) => c,
            Err(e) => {
                lock(&self.agent.log).push(Entry::Stopped(format!(
                    "couldn't copy the pictures into the film: {e}"
                )));
                return;
            }
        };
        self.agent.attached.clear();
        self.flush();
        self.agent.input.clear();
        let images: Vec<PathBuf> = copied.iter().map(|r| root.join(r)).collect();
        lock(&self.agent.log).push(Entry::Asked {
            text: text.clone(),
            images: images.clone(),
        });
        let told = std::mem::take(&mut *lock(&self.agent.told));
        let mut sent = if told.is_empty() {
            text.clone()
        } else {
            format!("(Since you last heard: {})\n\n{text}", told.join(" "))
        };
        let sees = self.agent_sees(&model);
        if !copied.is_empty() {
            let list: Vec<String> = copied.iter().map(|r| format!("`{r}`")).collect();
            // A model that can't see them can still work from them: the image model can.
            let how = if sees {
                "They're files too: for something made from them, pass these paths in `refs` of \
                 element_anchor_generate, shot_image or shot_frame, or add one as it is with \
                 element_anchor or shot_image `file`."
            } else {
                "You can't see them, but the image model can: for something made from them, pass \
                 these paths in `refs` of element_anchor_generate, shot_image or shot_frame, and \
                 say in the prompt what to take from each. Add one as it is with element_anchor \
                 or shot_image `file`. Don't ask what's in them unless it matters for the words."
            };
            sent.push_str(&format!(
                "\n\n(Pictures attached: {}. {how})",
                list.join(", ")
            ));
        }
        let ask = Message {
            images: if sees { images } else { vec![] },
            ..Message::new(Role::User, sent.trim())
        };
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let short = if text.is_empty() {
            "pictures".to_string()
        } else {
            text
        };
        self.agent.run = Some(Run {
            ask: short,
            stop: stop.clone(),
            done: done.clone(),
            before: Snapshot::of(&root),
        });
        let hands = InApp {
            host,
            film: root,
            model,
        };
        let (agent, log, ctx) = (
            self.agent.agent.clone(),
            self.agent.log.clone(),
            ctx.clone(),
        );
        std::thread::spawn(move || {
            // A panic in a plugin call mustn't leave the panel working for ever.
            let went = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut a = lock(&agent);
                a.ask_with(&hands, ask, &stop, &mut |e| {
                    apply(&mut lock(&log), e);
                    ctx.request_repaint();
                });
            }));
            if went.is_err() {
                lock(&log).push(Entry::Stopped("something broke; ask again".into()));
            }
            done.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        });
    }

    /// A finished ask becomes one step to undo, and the film is read again.
    pub(crate) fn follow_agent(&mut self) {
        let finished = self
            .agent
            .run
            .as_ref()
            .is_some_and(|r| r.done.load(Ordering::Relaxed));
        if finished {
            let run = self.agent.run.take().unwrap();
            self.flush();
            let name = format!("Agent: {}", crate::short(&run.ask, 40));
            self.record_outside(name, run.before);
            self.reload();
            self.agent.changed.store(true, Ordering::Relaxed);
        }
        self.save_chat();
    }

    pub(crate) fn stop_agent(&mut self) {
        if let Some(r) = &self.agent.run {
            r.stop.store(true, Ordering::Relaxed);
        }
    }

    /// A new conversation; what was done stays done.
    pub(crate) fn new_chat(&mut self) {
        if self.agent.run.is_some() {
            return;
        }
        self.agent.agent = Arc::default();
        lock(&self.agent.log).clear();
        lock(&self.agent.told).clear();
        let _ = std::fs::remove_file(self.project.root.join(CHAT));
    }

    /// Spends what card `i` waits on, on a thread.
    fn spend_card(&mut self, ctx: &egui::Context, i: usize) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let plan = {
            let mut log = lock(&self.agent.log);
            let Some(Entry::Price { plan, state, .. }) = log.get_mut(i) else {
                return;
            };
            *state = Spend::Spending;
            plan.clone()
        };
        let Plan::Run { args, .. } = plan else { return };
        let (log, told, film, ctx, changed) = (
            self.agent.log.clone(),
            self.agent.told.clone(),
            self.project.root.clone(),
            ctx.clone(),
            self.agent.changed.clone(),
        );
        self.agent.changed.store(true, Ordering::Relaxed);
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                host.tool(&film, &args, Some(true))
            }))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("something broke while spending")));
            let line = |s: &str| s.lines().last().unwrap_or("").to_string();
            let state = match r {
                Ok((true, out)) => {
                    lock(&told).push(format!(
                        "the user went ahead with `{}`, which said: {}.",
                        args.join(" "),
                        line(&out)
                    ));
                    Spend::Spent(line(&out))
                }
                Ok((false, out)) => Spend::Failed(line(&out)),
                Err(e) => Spend::Failed(format!("{e:#}")),
            };
            if let Some(Entry::Price { state: s, .. }) = lock(&log).get_mut(i) {
                *s = state;
            }
            changed.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        });
    }

    fn pass_card(&mut self, i: usize) {
        if let Some(Entry::Price { state, about, .. }) = lock(&self.agent.log).get_mut(i)
            && *state == Spend::Waiting
        {
            *state = Spend::Passed;
            lock(&self.agent.told).push(format!("the user said no to \"{about}\" for now."));
            self.agent.changed.store(true, Ordering::Relaxed);
        }
    }

    /// The panel on the right, when it's open.
    pub(crate) fn agent_panel(&mut self, ui: &mut egui::Ui) {
        if !self.agent.open {
            return;
        }
        self.load_chat();
        let model = self.agent_model();
        egui::Panel::right("agent")
            .resizable(true)
            .default_size(380.0)
            .size_range(300.0..=640.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::RACK)
                    .stroke(egui::Stroke::new(1.0, theme::LINE))
                    .inner_margin(egui::Margin::symmetric(14, 12)),
            )
            .show(ui, |ui| {
                let hovering = self.take_drops(ui);
                let whole = ui.max_rect();
                self.agent_header(ui, model.as_ref());
                ui.add_space(8.0);
                let Some(_) = model else {
                    ui.add_space(40.0);
                    kit::empty(ui, icon::SPARKLE, "Pick a chat model for the agent first.");
                    ui.vertical_centered(|ui| {
                        if kit::primary_button(ui, Some(icon::SETTINGS), "Choose a model").clicked()
                        {
                            self.wants_agent_prefs = true;
                        }
                    });
                    return;
                };
                // The box to ask in sits at the bottom and grows up with what's attached.
                egui::Panel::bottom("agent input")
                    .frame(egui::Frame::NONE)
                    .resizable(false)
                    .show_separator_line(false)
                    .show(ui, |ui| {
                        ui.add_space(8.0);
                        // Its own id, so the buttons keep theirs however the talk above changes.
                        ui.push_id("agent input", |ui| self.agent_input(ui));
                    });
                let mut act = None;
                egui::ScrollArea::vertical()
                    .id_salt("agent log")
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        act = self.agent_log(ui);
                    });
                match act {
                    Some(Card::Spend(i)) => self.spend_card(ui.ctx(), i),
                    Some(Card::Pass(i)) => self.pass_card(i),
                    None => {}
                }
                if hovering {
                    // The panel's margins too.
                    drop_here(ui, whole.expand2(egui::vec2(14.0, 12.0)));
                }
            });
    }

    fn agent_header(&mut self, ui: &mut egui::Ui, model: Option<&ModelRef>) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(icon::SPARKLE)
                    .font(theme::icon(18.0))
                    .color(theme::TUNGSTEN),
            );
            ui.label(
                RichText::new("Agent")
                    .font(theme::section())
                    .color(theme::PAPER),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if kit::icon_button(ui, icon::CLOSE, "Close the agent").clicked() {
                    self.agent.open = false;
                }
                let can = !self.agent.running() && !lock(&self.agent.log).is_empty();
                if ui
                    .add_enabled(can, egui::Button::new("New chat"))
                    .on_hover_text("start over; what it did stays done")
                    .clicked()
                {
                    self.new_chat();
                }
            });
        });
        if let Some(m) = model {
            self.model_pick(ui, m);
        }
    }

    /// The model it talks with, changeable as it goes. A pick is the film's own, as in Film
    /// settings, so it stays; one step to undo.
    fn model_pick(&mut self, ui: &mut egui::Ui, now: &ModelRef) {
        let models: Vec<(ModelRef, bool)> = self
            .plugins
            .iter()
            .flat_map(|d| {
                d.models
                    .iter()
                    .filter(|m| m.op == Op::TextChat && m.tools)
                    .map(|m| (ModelRef::new(&d.name, &m.id), m.images))
            })
            .collect();
        let own = self
            .project
            .config
            .model_set(shotline_core::Task::Assistant);
        let every = shotline_core::UserConfig::load(&self.user_dir)
            .ok()
            .and_then(|u| u.assistant);
        let named = |m: &ModelRef| format!("{} · {}", m.plugin, m.model);
        let mut to: Option<Option<ModelRef>> = None;
        ui.add_enabled_ui(!self.agent.running(), |ui| {
            let r = egui::ComboBox::from_id_salt("agent model")
                .selected_text(RichText::new(named(now)).small().color(theme::DUST))
                .width(220.0)
                .height(360.0)
                .show_ui(ui, |ui| {
                    ui.set_min_width(300.0);
                    for (m, sees) in &models {
                        let mut job = egui::text::LayoutJob::default();
                        let style = ui.style();
                        RichText::new(named(m)).color(theme::PAPER).append_to(
                            &mut job,
                            style,
                            egui::FontSelection::Default,
                            egui::Align::Min,
                        );
                        RichText::new(if *sees {
                            "\nsees pictures"
                        } else {
                            "\ncan't see pictures"
                        })
                        .small()
                        .color(theme::DUST)
                        .append_to(
                            &mut job,
                            style,
                            egui::FontSelection::Default,
                            egui::Align::Min,
                        );
                        if ui.selectable_label(m == now, job).clicked() && m != now {
                            to = Some(Some(m.clone()));
                        }
                    }
                    if let (Some(_), Some(e)) = (&own, &every) {
                        ui.separator();
                        if ui
                            .selectable_label(false, format!("Every film's: {}", named(e)))
                            .clicked()
                        {
                            to = Some(None);
                        }
                    }
                    ui.separator();
                    if ui.selectable_label(false, "Every film's model…").clicked() {
                        self.wants_agent_prefs = true;
                    }
                });
            r.response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::ComboBox, true, "Agent model")
            });
            r.response.on_hover_text(if own.is_some() {
                "this film's; it goes on with the talk as it is"
            } else {
                "every film's, from Preferences; a pick here is this film's own"
            });
        });
        if let Some(to) = to {
            self.apply(vec![Action::Model(shotline_core::Task::Assistant, to)]);
        }
    }

    /// The conversation. Returns a card that was clicked.
    fn agent_log(&mut self, ui: &mut egui::Ui) -> Option<Card> {
        let log = self.agent.log();
        if log.is_empty() {
            ui.add_space(30.0);
            kit::empty(
                ui,
                icon::SPARKLE,
                "Ask for anything in the film: \"break chapter 2 into shots\", \"write prompts \
                 for the shots without one\". Nothing that costs more than its own chat is \
                 spent without your click.",
            );
            return None;
        }
        let mut out = None;
        let t = ui.input(|i| i.time);
        for (i, e) in log.iter().enumerate() {
            match e {
                Entry::Asked { text, images } => {
                    ui.add_space(6.0);
                    if !images.is_empty() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                            for p in images.iter().rev() {
                                let name = p.display().to_string();
                                self.thumbs
                                    .tile(ui, p, egui::Vec2::splat(ASKED_TILE), &name);
                            }
                        });
                        ui.add_space(4.0);
                    }
                    if !text.is_empty() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                            egui::Frame::new()
                                .fill(theme::RAISED)
                                .corner_radius(theme::R_ROW)
                                .inner_margin(egui::Margin::symmetric(10, 7))
                                .show(ui, |ui| {
                                    ui.set_max_width(ui.available_width() * 0.85);
                                    ui.add(
                                        egui::Label::new(RichText::new(text).color(theme::PAPER))
                                            .wrap(),
                                    );
                                });
                        });
                    }
                    ui.add_space(4.0);
                }
                Entry::Said(text) => {
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(RichText::new(text).color(theme::PAPER))
                            .wrap()
                            .selectable(true),
                    );
                    ui.add_space(4.0);
                }
                Entry::Step { about, state, .. } => {
                    ui.horizontal(|ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                        let c = rect.center();
                        match state {
                            Step::Running => {
                                kit::ring(ui.painter(), c, 5.5, 1.8, theme::STEEL, t);
                                ui.ctx().request_repaint();
                            }
                            Step::Ok => kit::glyph(ui.painter(), c, icon::CHECK, 13.0, theme::GO),
                            Step::Failed(_) => {
                                kit::glyph(ui.painter(), c, icon::FAILED, 13.0, theme::FLAG)
                            }
                        }
                        let color = match state {
                            Step::Failed(_) => theme::FLAG,
                            _ => theme::GRAPHITE,
                        };
                        let r =
                            ui.add(egui::Label::new(RichText::new(about).color(color)).truncate());
                        if let Step::Failed(why) = state {
                            r.on_hover_text(why);
                        }
                    });
                }
                Entry::Price {
                    about,
                    price,
                    state,
                    ..
                } => {
                    ui.add_space(4.0);
                    if let Some(c) = price_card(ui, i, about, price, state) {
                        out = Some(c);
                    }
                    ui.add_space(4.0);
                }
                Entry::Rounds { n, cost } => {
                    let s = if *n == 1 { "" } else { "s" };
                    ui.label(
                        RichText::new(format!("{n} round{s} of chat · {cost}"))
                            .small()
                            .color(theme::DUST),
                    );
                }
                Entry::Stopped(why) => {
                    ui.label(RichText::new(why).color(theme::FLAG));
                }
            }
        }
        if self.agent.running() {
            ui.horizontal(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                kit::ring(ui.painter(), rect.center(), 5.5, 1.8, theme::TUNGSTEN, t);
                ui.label(RichText::new("working…").color(theme::DUST));
            });
            ui.ctx().request_repaint();
        }
        out
    }

    fn agent_input(&mut self, ui: &mut egui::Ui) {
        let running = self.agent.running();
        let mut send = false;
        egui::Frame::new()
            .fill(theme::CARD)
            .stroke(egui::Stroke::new(1.0, theme::EDGE))
            .corner_radius(theme::R_CARD)
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.attached_row(ui);
                let r = ui.add(
                    egui::TextEdit::multiline(&mut self.agent.input)
                        .hint_text(RichText::new("Ask the co-director…").color(theme::DUST))
                        .frame(egui::Frame::NONE)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .return_key(Some(egui::KeyboardShortcut::new(
                            egui::Modifiers::SHIFT,
                            egui::Key::Enter,
                        ))),
                );
                r.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Ask the agent")
                });
                if r.has_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift)
                {
                    send = true;
                }
                ui.horizontal(|ui| {
                    let full = self.agent.attached.len() >= MOST_PICTURES;
                    let pick = ui
                        .add_enabled_ui(!full, |ui| {
                            kit::icon_button(ui, icon::IMAGE, "Attach a picture")
                        })
                        .inner
                        .on_hover_text("or drop pictures on the panel");
                    if pick.clicked()
                        && let Some(f) = self
                            .pick_file(rfd::FileDialog::new().add_filter("Pictures", &PICTURE_EXTS))
                    {
                        self.attach(f);
                    }
                    ui.label(
                        RichText::new("Shift+Enter for a new line")
                            .small()
                            .color(theme::FAINT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if running {
                            if kit::ghost_button(ui, icon::PAUSE, "Stop").clicked() {
                                self.stop_agent();
                            }
                        } else {
                            let ready = !self.agent.input.trim().is_empty()
                                || !self.agent.attached.is_empty();
                            let b = ui.add_enabled_ui(ready, |ui| {
                                kit::primary_button(ui, Some(icon::UP), "Send")
                            });
                            if b.inner.clicked() {
                                send = true;
                            }
                        }
                    });
                });
            });
        if send && !running {
            self.ask_agent(ui.ctx());
        }
    }
}

/// Side of a picture in the conversation, and of one waiting to go.
const ASKED_TILE: f32 = 72.0;
const WAITING_TILE: f32 = 52.0;

impl App {
    /// Pictures dropped on the app while the panel is open go with the next ask. Returns
    /// whether some are being held over it.
    fn take_drops(&mut self, ui: &mut egui::Ui) -> bool {
        let (dropped, hovering) = ui.input(|i| {
            (
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .filter(|p| !p.as_os_str().is_empty())
                    .collect::<Vec<_>>(),
                !i.raw.hovered_files.is_empty(),
            )
        });
        for p in dropped {
            self.attach(p);
        }
        hovering
    }

    /// The pictures waiting to go, each with a way to take it off.
    fn attached_row(&mut self, ui: &mut egui::Ui) {
        if self.agent.attached.is_empty() {
            return;
        }
        let mut gone = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            for (i, p) in self.agent.attached.clone().iter().enumerate() {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let tile = ui.scope(|ui| {
                    self.thumbs.tile(
                        ui,
                        p,
                        egui::Vec2::splat(WAITING_TILE),
                        &p.display().to_string(),
                    );
                });
                let at = tile.response.rect.right_top();
                tile.response.on_hover_text(&name);
                let x = egui::Rect::from_center_size(
                    at + egui::vec2(-8.0, 8.0),
                    egui::vec2(16.0, 16.0),
                );
                let r = ui.interact(x, ui.scope_id().with(("unattach", i)), egui::Sense::click());
                r.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Take off {name}"))
                });
                let fill = if r.hovered() {
                    theme::FLAG
                } else {
                    theme::RAISED
                };
                ui.painter().circle_filled(x.center(), 8.0, fill);
                kit::glyph(ui.painter(), x.center(), icon::CLOSE, 10.0, theme::PAPER);
                if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    gone = Some(i);
                }
            }
        });
        if let Some(i) = gone {
            self.agent.attached.remove(i);
        }
        if let Some(m) = self.agent_model().filter(|m| !self.agent_sees(m)) {
            ui.add_space(2.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(
                    RichText::new(icon::WARNING)
                        .font(theme::icon(13.0))
                        .color(theme::TUNGSTEN),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "{} can't see pictures. It gets them as files for the image model to \
                         work from. To have it look at them, pick one that sees pictures up \
                         top.",
                            m.model
                        ))
                        .small()
                        .color(theme::GRAPHITE),
                    )
                    .wrap(),
                );
            });
        }
        ui.add_space(6.0);
    }
}

/// Over the whole panel, on top of it: where to let go.
fn drop_here(ui: &egui::Ui, rect: egui::Rect) {
    let p = ui.ctx().layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        ui.scope_id().with("agent drop"),
    ));
    p.rect_filled(rect, theme::R_CARD, theme::RACK.gamma_multiply(0.94));
    p.rect_stroke(
        rect.shrink(6.0),
        theme::R_CARD,
        egui::Stroke::new(1.5, theme::TUNGSTEN_DEEP),
        egui::StrokeKind::Inside,
    );
    kit::glyph(
        &p,
        rect.center() - egui::vec2(0.0, 18.0),
        icon::IMAGE,
        30.0,
        theme::TUNGSTEN,
    );
    p.text(
        rect.center() + egui::vec2(0.0, 18.0),
        egui::Align2::CENTER_CENTER,
        "Drop pictures for the agent",
        egui::FontId::proportional(14.0),
        theme::PAPER,
    );
}

pub(crate) enum Card {
    Spend(usize),
    Pass(usize),
}

/// What's waiting to be spent, with its price and the buttons.
fn price_card(
    ui: &mut egui::Ui,
    i: usize,
    about: &str,
    price: &str,
    state: &Spend,
) -> Option<Card> {
    let mut out = None;
    let edge = match state {
        Spend::Waiting => theme::TUNGSTEN_DEEP,
        Spend::Failed(_) => theme::FLAG,
        _ => theme::LINE,
    };
    egui::Frame::new()
        .fill(theme::CARD)
        .stroke(egui::Stroke::new(1.0, edge))
        .corner_radius(theme::R_CARD)
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(icon::COST)
                        .font(theme::icon(15.0))
                        .color(theme::TUNGSTEN),
                );
                let what = about.replacen("Pricing ", "", 1);
                let mut c = what.chars();
                let what: String = c
                    .next()
                    .map(|f| f.to_uppercase().chain(c).collect())
                    .unwrap_or_default();
                ui.label(
                    RichText::new(what)
                        .family(egui::FontFamily::Name(theme::SEMIBOLD.into()))
                        .color(theme::PAPER),
                );
            });
            ui.add_space(4.0);
            // The command's own lines, e.g. the model and the price; its prompt line isn't for
            // reading here.
            let shown: Vec<&str> = price
                .lines()
                .filter(|l| !l.contains("[y/N]") && !l.trim().is_empty())
                .collect();
            ui.add(
                egui::Label::new(
                    RichText::new(shown.join("\n"))
                        .small()
                        .color(theme::GRAPHITE),
                )
                .wrap(),
            );
            if let Some(ask) = price.lines().find(|l| l.contains("[y/N]")) {
                let ask = ask
                    .split("[y/N]")
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches('?');
                ui.label(RichText::new(ask).color(theme::TUNGSTEN_LIT));
            }
            ui.add_space(6.0);
            match state {
                Spend::Waiting => {
                    ui.horizontal(|ui| {
                        if kit::primary_button(ui, Some(icon::COST), "Spend").clicked() {
                            out = Some(Card::Spend(i));
                        }
                        if ui.button("Not now").clicked() {
                            out = Some(Card::Pass(i));
                        }
                    });
                }
                Spend::Spending => {
                    ui.horizontal(|ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                        let t = ui.input(|i| i.time);
                        kit::ring(ui.painter(), rect.center(), 5.5, 1.8, theme::STEEL, t);
                        ui.label(RichText::new("spending…").color(theme::DUST));
                    });
                    ui.ctx().request_repaint();
                }
                Spend::Spent(what) => {
                    kit::chip(ui, "spent", theme::GO, 0.0);
                    if !what.is_empty() {
                        ui.label(RichText::new(what).small().color(theme::DUST));
                    }
                }
                Spend::Failed(why) => {
                    ui.label(RichText::new(why).color(theme::FLAG));
                }
                Spend::Passed => {
                    kit::chip(ui, "not now", theme::DUST, 0.0);
                }
            }
        });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn costs_add_up_in_one_unit() {
        assert_eq!(add_cost("0.002 USD", "0.003 USD"), "0.005 USD");
        assert_eq!(add_cost("0.002 USD", "nothing charged"), "nothing charged");
        assert_eq!(add_cost("", "0.1 USD"), "0.1 USD");
    }

    #[test]
    fn the_rounds_line_stays_under_its_ask() {
        let asked = Entry::Asked {
            text: "hi".into(),
            images: vec![],
        };
        let mut log = vec![asked.clone()];
        apply(&mut log, Event::Cost("0.001 USD".into()));
        apply(&mut log, Event::Said("hello".into()));
        apply(&mut log, Event::Cost("0.001 USD".into()));
        assert_eq!(
            log,
            vec![
                asked,
                Entry::Said("hello".into()),
                Entry::Rounds {
                    n: 2,
                    cost: "0.002 USD".into()
                }
            ]
        );
    }
}
