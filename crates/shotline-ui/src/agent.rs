//! The agent panel: ask the co-director for something and watch it work. Its chat rounds are
//! paid as they go; anything that spends more waits on a card for a click.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use eframe::egui::{self, RichText};
use shotline_core::ModelRef;
use shotline_core::protocol::{Message, Tool};
use shotline_tools::Plan;
use shotline_tools::agent::{Agent, Event, Hands};

use crate::edit::Snapshot;
use crate::{App, Host, icon, kit, theme};

/// The log and the conversation are only ever pushed to, so one left by a panic is still fine.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One line of the conversation as the panel shows it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Entry {
    Asked(String),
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

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Step {
    Running,
    Ok,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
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
                .take_while(|x| !matches!(x, Entry::Asked(_)))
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
        .rposition(|x| matches!(x, Entry::Asked(_)))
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

    /// Sends what's typed to the agent, on a thread.
    pub(crate) fn ask_agent(&mut self, ctx: &egui::Context) {
        let text = self.agent.input.trim().to_string();
        if text.is_empty() || self.agent.run.is_some() {
            return;
        }
        let (Some(host), Some(model)) = (self.host.clone(), self.agent_model()) else {
            return;
        };
        self.flush();
        self.agent.input.clear();
        lock(&self.agent.log).push(Entry::Asked(text.clone()));
        let told = std::mem::take(&mut *lock(&self.agent.told));
        let sent = if told.is_empty() {
            text.clone()
        } else {
            format!("(Since you last heard: {})\n\n{text}", told.join(" "))
        };
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        self.agent.run = Some(Run {
            ask: text,
            stop: stop.clone(),
            done: done.clone(),
            before: Snapshot::of(&self.project.root),
        });
        let hands = InApp {
            host,
            film: self.project.root.clone(),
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
                a.ask(&hands, &sent, &stop, &mut |e| {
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
        if !finished {
            return;
        }
        let run = self.agent.run.take().unwrap();
        self.flush();
        let name = format!("Agent: {}", crate::short(&run.ask, 40));
        self.record_outside(name, run.before);
        self.reload();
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
        let (log, told, film, ctx) = (
            self.agent.log.clone(),
            self.agent.told.clone(),
            self.project.root.clone(),
            ctx.clone(),
        );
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
            ctx.request_repaint();
        });
    }

    fn pass_card(&mut self, i: usize) {
        if let Some(Entry::Price { state, about, .. }) = lock(&self.agent.log).get_mut(i)
            && *state == Spend::Waiting
        {
            *state = Spend::Passed;
            lock(&self.agent.told).push(format!("the user said no to \"{about}\" for now."));
        }
    }

    /// The panel on the right, when it's open.
    pub(crate) fn agent_panel(&mut self, ui: &mut egui::Ui) {
        if !self.agent.open {
            return;
        }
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
                let input_h = 96.0;
                let h = (ui.available_height() - input_h).max(80.0);
                let mut act = None;
                egui::ScrollArea::vertical()
                    .id_salt("agent log")
                    .max_height(h)
                    .min_scrolled_height(h)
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
                ui.add_space(8.0);
                // Its own id, so the buttons keep theirs however the conversation above changes.
                ui.push_id("agent input", |ui| self.agent_input(ui));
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
            let r = ui.add(
                egui::Label::new(
                    RichText::new(format!("{} · {}", m.plugin, m.model))
                        .small()
                        .color(theme::DUST),
                )
                .sense(egui::Sense::click()),
            );
            if r.on_hover_text("change it in Preferences, Agent")
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                self.wants_agent_prefs = true;
            }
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
                Entry::Asked(text) => {
                    ui.add_space(6.0);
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
                    ui.label(
                        RichText::new("Enter sends · Shift+Enter for a new line")
                            .small()
                            .color(theme::FAINT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if running {
                            if kit::ghost_button(ui, icon::PAUSE, "Stop").clicked() {
                                self.stop_agent();
                            }
                        } else {
                            let ready = !self.agent.input.trim().is_empty();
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
        let mut log = vec![Entry::Asked("hi".into())];
        apply(&mut log, Event::Cost("0.001 USD".into()));
        apply(&mut log, Event::Said("hello".into()));
        apply(&mut log, Event::Cost("0.001 USD".into()));
        assert_eq!(
            log,
            vec![
                Entry::Asked("hi".into()),
                Entry::Said("hello".into()),
                Entry::Rounds {
                    n: 2,
                    cost: "0.002 USD".into()
                }
            ]
        );
    }
}
