//! The Assets page: every image the film has made in one grid, grouped by what it was made for,
//! with where each is used. Thrown out ones can be shown, put back, or deleted for good.

use eframe::egui::{self, RichText};
use shotline_core::MadeImage;

use crate::edit::Action;
use crate::{App, PAGE, grouped, icon, kit, page, short, theme};

const TILE: egui::Vec2 = egui::vec2(168.0, 112.0);

#[derive(Default)]
pub(crate) struct View {
    pub thrown: bool,
    /// Thrown out jobs whose files are to be deleted, once it's agreed to.
    pub delete: Option<Vec<String>>,
}

enum Did {
    Act(Box<Action>),
    Delete(Vec<String>),
    Go(crate::busy::Go),
}

fn size(m: &MadeImage) -> u64 {
    std::fs::metadata(&m.path).map_or(0, |x| x.len())
}

pub(crate) fn bytes(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1u64 << 20) as f64),
        n => format!("{} KB", n.div_ceil(1 << 10)),
    }
}

impl App {
    /// What an image was made for, as its group's heading.
    fn made_for(&self, m: &MadeImage) -> String {
        if let Some(h) = &m.element {
            let name = self
                .film
                .elements
                .iter()
                .find(|(e, _)| &e.handle == h)
                .map_or(String::new(), |(e, _)| e.name.clone());
            format!("@{h}  {name}")
        } else if let Some(r) = m.shot {
            self.shot_names()
                .get(&r)
                .map_or_else(|| r.to_string(), |(_, s)| s.clone())
        } else {
            "Not made for anything in particular".into()
        }
    }

    pub(crate) fn assets(&mut self, ui: &mut egui::Ui) {
        let mut did = None;
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BAY))
            .show(ui, |ui| {
                page(ui, PAGE, |ui| did = self.assets_page(ui));
            });
        match did {
            Some(Did::Act(a)) => self.apply(vec![*a]),
            Some(Did::Delete(ids)) => self.assets.delete = Some(ids),
            Some(Did::Go(g)) => self.go_to(&g),
            None => {}
        }
        self.delete_dialog(ui);
    }

    fn assets_page(&mut self, ui: &mut egui::Ui) -> Option<Did> {
        let mut did = None;
        let shown = self.film.images.len();
        let thrown = self.film.thrown.len();
        let used: u64 = self.film.images.iter().map(size).sum();
        let spare: u64 = self.film.thrown.iter().map(size).sum();
        kit::page_title(
            ui,
            "Assets",
            Some(&format!(
                "{shown} image{} · {}",
                if shown == 1 { "" } else { "s" },
                bytes(used)
            )),
        );
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_enabled(
                thrown > 0,
                egui::Checkbox::new(
                    &mut self.assets.thrown,
                    format!("Show thrown out ({thrown})"),
                ),
            )
            .on_hover_text("images taken off the lists, still on disk")
            .on_disabled_hover_text("nothing has been thrown out");
            if self.assets.thrown && thrown > 0 {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if kit::danger_button(ui, &format!("Delete thrown out ({})…", bytes(spare)))
                        .on_hover_text("delete their files to get the space back")
                        .clicked()
                    {
                        did = Some(Did::Delete(
                            self.film
                                .thrown
                                .iter()
                                .map(|m| m.job.id.to_string())
                                .collect(),
                        ));
                    }
                });
            }
        });
        ui.add_space(12.0);
        if shown == 0 && !(self.assets.thrown && thrown > 0) {
            kit::empty(
                ui,
                icon::IMAGE,
                "No images made yet. Make one from an element or a shot.",
            );
            return did;
        }

        // Groups in the order their newest image was made, each newest first.
        let mut all: Vec<MadeImage> = self.film.images.clone();
        if self.assets.thrown {
            all.extend(self.film.thrown.iter().cloned());
        }
        all.sort_by_key(|m| std::cmp::Reverse(m.job.id));
        let mut groups: Vec<(String, Vec<MadeImage>)> = vec![];
        for m in all {
            let g = self.made_for(&m);
            match groups.iter_mut().find(|(x, _)| *x == g) {
                Some((_, v)) => v.push(m),
                None => groups.push((g, vec![m])),
            }
        }
        for (name, images) in groups {
            kit::card(ui, |ui| {
                kit::card_title(ui, &name, Some(&images.len().to_string()));
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(12.0, 12.0);
                    for m in &images {
                        if let Some(d) = self.tile(ui, m) {
                            did = Some(d);
                        }
                    }
                });
            });
            ui.add_space(12.0);
        }
        did
    }

    fn tile(&mut self, ui: &mut egui::Ui, m: &MadeImage) -> Option<Did> {
        let mut did = None;
        let id = m.job.id.to_string();
        let gone = m.job.discarded;
        let used = self.film.in_use.get(&m.path).cloned();
        let when = m
            .job
            .created
            .to_zoned(jiff::tz::TimeZone::system())
            .strftime("%b %-d %H:%M")
            .to_string();
        let about = m
            .job
            .brief
            .as_deref()
            .or(m.job.prompt.as_deref())
            .unwrap_or("")
            .to_string();
        let name = if about.is_empty() {
            when.clone()
        } else {
            format!("{when}  {}", short(&about, 40))
        };
        ui.vertical(|ui| {
            ui.set_width(TILE.x);
            let (rect, r) = ui.allocate_exact_size(TILE, egui::Sense::click());
            grouped::letterbox(ui, &mut self.thumbs, &m.path, &when, rect);
            if gone {
                ui.painter()
                    .rect_filled(rect, 2.0, theme::BAY.gamma_multiply(0.6));
            } else if r.hovered() {
                ui.painter().rect_stroke(
                    rect,
                    2.0,
                    egui::Stroke::new(1.5, theme::TUNGSTEN),
                    egui::StrokeKind::Inside,
                );
            }
            let hover = format!(
                "{when} · {} · {} · {}\n{about}",
                m.job.plugin,
                m.job.model,
                bytes(size(m))
            );
            let r = r.on_hover_text(hover);
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, &name));
            if r.clicked() {
                did = Some(Did::Go(self.where_made(m)));
            }
            let line = if about.is_empty() { &when } else { &about };
            ui.allocate_ui_with_layout(
                egui::vec2(TILE.x, 24.0),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    if gone {
                        if kit::icon_button(ui, icon::TRASH, &format!("Delete {name}"))
                            .on_hover_text("delete its file for good")
                            .clicked()
                        {
                            did = Some(Did::Delete(vec![id.clone()]));
                        }
                        if kit::icon_button(ui, icon::PUT_BACK, &format!("Put back {name}"))
                            .on_hover_text("put it back on the lists")
                            .clicked()
                        {
                            did = Some(Did::Act(Box::new(Action::KeepImage(id.clone()))));
                        }
                    } else if used.is_none()
                        && kit::icon_button(ui, icon::LEAVE_OUT, &format!("Throw out {name}"))
                            .on_hover_text("off the lists; what it cost stays in the ledger")
                            .clicked()
                    {
                        did = Some(Did::Act(Box::new(Action::ForgetImage(id.clone()))));
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(line).small().color(theme::GRAPHITE))
                                .truncate(),
                        );
                    });
                },
            );
            match (&used, gone) {
                (_, true) => {
                    kit::chip(ui, "thrown out", theme::FAINT, 0.0);
                }
                (Some(at), _) => {
                    kit::chip(ui, &short(at, 26), theme::TUNGSTEN, 0.0).on_hover_text(at);
                }
                (None, _) => {}
            }
        });
        did
    }

    /// Where a click on an image goes: its element, or its shot.
    fn where_made(&self, m: &MadeImage) -> crate::busy::Go {
        match (&m.element, m.shot) {
            (Some(h), _) => crate::busy::Go::Element(h.clone()),
            (None, Some(r)) => crate::busy::Go::Shot(r),
            (None, None) => crate::busy::Go::Assets,
        }
    }

    fn delete_dialog(&mut self, ui: &mut egui::Ui) {
        let Some(ids) = self.assets.delete.clone() else {
            return;
        };
        let doomed: Vec<&MadeImage> = self
            .film
            .thrown
            .iter()
            .filter(|m| ids.contains(&m.job.id.to_string()))
            .collect();
        let freed: u64 = doomed.iter().map(|m| size(m)).sum();
        let n = doomed.len();
        let mut go = false;
        let mut cancel = false;
        let ctx = ui.ctx().clone();
        let modal = crate::modal(&ctx, "delete thrown out", |ui| {
            ui.set_width(kit::modal_width(&ctx, 0.4, 340.0, 460.0));
            ui.heading(if n == 1 {
                "Delete this image for good?".to_string()
            } else {
                format!("Delete {n} images for good?")
            });
            ui.add_space(6.0);
            ui.label(format!(
                "Frees {}. What {} cost stays in the ledger. This can't be undone.",
                bytes(freed),
                if n == 1 { "it" } else { "they" }
            ));
            ui.add_space(12.0);
            (go, cancel) = kit::footer(ui, "Delete", kit::Main::Danger, n > 0, "Cancel");
        });
        if cancel || modal.should_close() {
            self.assets.delete = None;
        }
        if !go {
            return;
        }
        self.assets.delete = None;
        let mut freed = 0;
        for id in &ids {
            let r = id
                .parse()
                .map_err(anyhow::Error::from)
                .and_then(|u| Ok(self.project.delete_outputs(u)?));
            match r {
                Ok(b) => freed += b,
                Err(e) => self.error(format!("couldn't delete it: {e:#}")),
            }
        }
        self.reload();
        self.info(format!("deleted, {} freed", bytes(freed)));
    }
}
