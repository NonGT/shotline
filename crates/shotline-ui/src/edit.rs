//! Changing the project from the app. Widgets only edit `Form`; once nothing has focus the form is
//! compared with the shot as read from disk, and each difference becomes an `Action`. `apply` is
//! the one place that writes, through shotline-core like the CLI, and it keeps each shot as it was
//! before and after so the change can be undone.

use shotline_core::ledger::money;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use shotline_core::{
    CONFIG_FILE, Element, Format, Kind, ModelRef, Project, Shot, ShotRef, TIMELINE_FILE, Take,
    Task, Timeline, Track, Transition, Under, Voice,
};

use crate::App;

/// What's typed into the open shot's fields.
#[derive(Default, Clone, PartialEq)]
pub(crate) struct Form {
    pub shot: Option<ShotRef>,
    pub title: String,
    pub plot: String,
    pub prompt: String,
    pub frame_prompt: String,
    pub duration: f64,
    pub transition: Transition,
    /// The take of the shot before it starts on, by id; None for that shot's selected take.
    pub continue_from: Option<String>,
    pub recipe: Option<String>,
    /// Plugin and model instead of the film's.
    pub model: Option<(String, String)>,
    /// What each of the shot's own images shows.
    pub image_notes: Vec<String>,
    /// What each element anchor it sends shows here, by path.
    pub anchor_notes: std::collections::BTreeMap<String, String>,
    /// Instead of the film's.
    pub resolution: Option<String>,
    pub lines: Vec<LineForm>,
    /// The line being added.
    pub new: LineForm,
    /// The row for a new line is showing.
    pub adding: bool,
}

#[derive(Default, Clone, PartialEq)]
pub(crate) struct LineForm {
    pub who: String,
    pub text: String,
    /// Seconds into the shot, or empty to follow the line before.
    pub at: String,
}

impl LineForm {
    fn of(l: &shotline_core::Line) -> LineForm {
        LineForm {
            who: l.who.clone(),
            text: l.text.clone(),
            at: l.at.map(money).unwrap_or_default(),
        }
    }

    fn at(&self) -> anyhow::Result<Option<f64>> {
        let t = self.at.trim().trim_end_matches('s').trim();
        if t.is_empty() || t == "next" {
            return Ok(None);
        }
        t.parse()
            .map(Some)
            .map_err(|_| anyhow::anyhow!("\"{}\" isn't a number of seconds", self.at))
    }
}

/// What's typed into the open element's fields.
#[derive(Default, Clone, PartialEq)]
pub(crate) struct ElementForm {
    pub handle: Option<String>,
    pub name: String,
    pub description: String,
    pub voice: VoiceForm,
    /// Anchor labels by file name; an empty one is dropped.
    pub labels: BTreeMap<String, String>,
}

#[derive(Default, Clone, PartialEq)]
pub(crate) struct VoiceForm {
    pub plugin: String,
    pub model: String,
    pub voice_id: String,
    /// One `key = value` a line.
    pub settings: String,
}

impl ElementForm {
    pub fn of(el: &Element) -> ElementForm {
        let v = el.voice.clone().unwrap_or_default();
        ElementForm {
            handle: Some(el.handle.clone()),
            name: el.name.clone(),
            description: el.description.clone(),
            voice: VoiceForm {
                plugin: v.plugin,
                model: v.model.unwrap_or_default(),
                voice_id: v.voice_id.unwrap_or_default(),
                settings: settings_text(&v.settings),
            },
            labels: el.labels.clone(),
        }
    }

    /// `el` with the form's fields.
    fn element(&self, el: &Element) -> anyhow::Result<Element> {
        let v = &self.voice;
        let some = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        let voice = match some(&v.plugin) {
            None => None,
            Some(plugin) => {
                let mut settings = toml::Table::new();
                for line in v.settings.lines().filter(|l| !l.trim().is_empty()) {
                    let Some((k, val)) = line.split_once('=') else {
                        anyhow::bail!("voice settings go one a line as key = value, not {line:?}");
                    };
                    settings.insert(k.trim().to_string(), setting_value(val));
                }
                Some(Voice {
                    plugin,
                    model: some(&v.model),
                    voice_id: some(&v.voice_id),
                    settings,
                })
            }
        };
        let name = self.name.trim();
        if name.is_empty() {
            anyhow::bail!("@{} needs a name", el.handle);
        }
        Ok(Element {
            name: name.to_string(),
            description: self.description.clone(),
            voice,
            labels: self.labels.clone(),
            ..el.clone()
        })
    }
}

/// A typed setting: TOML when it parses, else the text as a string.
pub(crate) fn setting_value(text: &str) -> toml::Value {
    let t = text.trim();
    t.parse::<toml::Value>()
        .unwrap_or_else(|_| toml::Value::String(t.to_string()))
}

pub(crate) fn settings_text(t: &toml::Table) -> String {
    t.iter().map(|(k, v)| format!("{k} = {v}\n")).collect()
}

/// The `key = value` lines that parse; `element` complains about the rest.
pub(crate) fn settings_table(text: &str) -> toml::Table {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), setting_value(v)))
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

/// The element being added.
#[derive(Clone)]
pub(crate) struct NewElement {
    pub kind: Kind,
    pub name: String,
    pub handle: String,
}

impl Default for NewElement {
    fn default() -> NewElement {
        NewElement {
            kind: Kind::Cast,
            name: String::new(),
            handle: String::new(),
        }
    }
}

pub(crate) enum Field {
    Title(String),
    Plot(String),
    Prompt(String),
    FramePrompt(String),
    Duration(f64),
    Transition(Transition),
    ContinueFrom(Option<String>),
    Recipe(Option<String>),
    Model(Option<(String, String)>),
    Resolution(Option<String>),
}

impl Field {
    fn name(&self) -> &'static str {
        match self {
            Field::Title(_) => "Title",
            Field::Plot(_) => "Plot",
            Field::Prompt(_) => "Prompt",
            Field::FramePrompt(_) => "Frame prompt",
            Field::Duration(_) => "Length",
            Field::Transition(_) => "Transition",
            Field::ContinueFrom(_) => "Continue from",
            Field::Recipe(_) => "Recipe",
            Field::Model(_) => "Model",
            Field::Resolution(_) => "Resolution",
        }
    }
}

pub(crate) enum Action {
    Set(ShotRef, Field),
    AddLine(ShotRef, LineForm),
    /// A line added with a recording made somewhere else, copied in as what it sends.
    ImportLine(ShotRef, LineForm, PathBuf),
    /// A recording made somewhere else of line `i`'s words, picked for it.
    ImportRecording(ShotRef, usize, PathBuf),
    /// A sound from a file over a take in the cut, starting that many seconds into it.
    AddSound(Under, PathBuf, f64),
    /// A sound already made, like a recording, over a take; by job id.
    AddSoundJob(Under, String, f64),
    /// A take's sound taken off, by its job id.
    RemoveSound(Under, String),
    /// A laid sound moved, trimmed or turned up or down.
    SetSound(Under, shotline_core::TakeSound),
    SetLine(ShotRef, usize, LineForm),
    RemoveLine(ShotRef, usize),
    /// The recording a line sends, by job id, or None to make it with each take.
    PickRecording(ShotRef, usize, Option<String>),
    /// A recording thrown out, by job id; lines of the shot that sent it go back to their words.
    DeleteRecording(ShotRef, String),
    MoveLine(ShotRef, usize, usize),
    Select(Take),
    /// Off the list; its files stay, as the ledger points at them.
    RemoveTake(Take),
    Story(String),
    Style(String),
    Format(Format),
    /// One of a model's options for the whole film; None takes it out.
    Param {
        plugin: String,
        model: String,
        key: String,
        value: Option<toml::Value>,
    },
    /// The film's default model for a job; None takes it out where it can be.
    Model(Task, Option<ModelRef>),
    Budget(shotline_core::ledger::Budgets),
    AddChapter(String),
    RenameChapter(u32, String),
    /// A new shot at the end of the chapter, or after the given number.
    AddShot(u32, Option<u32>),
    /// To a place among the other shots of a chapter, by chapter number and index.
    MoveShot(ShotRef, u32, usize),
    DuplicateShot(ShotRef),
    RemoveShot(ShotRef),
    SaveElement(Element),
    AddElement(NewElement),
    /// Gone with its anchors, and off the shots that send it.
    RemoveElement(Element),
    /// Moved to another kind, anchors and all.
    SetKind(Element, Kind),
    /// Anchors i and j trade places, which sets which is Image 1.
    SwapAnchors(Element, usize, usize),
    /// An image file copied in as the element's next anchor.
    AddAnchor(Element, PathBuf),
    RemoveAnchor(Element, PathBuf),
    /// An image file copied in as the shot's next picture.
    AddShotImage(ShotRef, PathBuf),
    RemoveShotImage(ShotRef, usize),
    /// Picture `i` swapped for a new one, e.g. one made again.
    ReplaceShotImage(ShotRef, usize, PathBuf),
    /// A made image off the Browse existing list, by job id; its file stays.
    ForgetImage(String),
    /// A thrown out image back on the lists, by job id.
    KeepImage(String),
    ShotImageNote(ShotRef, usize, String),
    /// What an element's anchor shows in this shot, by its path.
    AnchorNote(ShotRef, String, String),
    /// A storyboard frame copied in, or None to take it away.
    SetFrame(ShotRef, Option<PathBuf>),
    /// An element's anchor left out of the shot (true) or put back.
    LeaveOut(ShotRef, String, bool),
    /// One anchor of an element sent with the shot: put back if it was left out, or the element
    /// attached with only this anchor.
    SendAnchor(ShotRef, String, String),
    Timeline(Timeline),
    /// Music for the cut; a file from outside the film is copied into music/ first.
    AddTrack(PathBuf),
}

impl Action {
    /// What it did, as Undo names it: "Prompt of 01-020".
    fn name(&self) -> String {
        match self {
            Action::Set(r, f) => format!("{} of {r}", f.name()),
            Action::AddLine(r, _) | Action::ImportLine(r, ..) => format!("New line of {r}"),
            Action::ImportRecording(r, ..) | Action::PickRecording(r, ..) => {
                format!("Recording of {r}")
            }
            Action::DeleteRecording(r, _) => format!("Deleted recording of {r}"),
            Action::SetLine(r, ..) | Action::MoveLine(r, ..) => format!("Line of {r}"),
            Action::RemoveLine(r, _) => format!("Removed line of {r}"),
            Action::AddShotImage(r, _)
            | Action::RemoveShotImage(r, _)
            | Action::ReplaceShotImage(r, ..) => format!("Pictures of {r}"),
            Action::ShotImageNote(r, ..) | Action::AnchorNote(r, ..) => format!("Note of {r}"),
            Action::SetFrame(r, _) => format!("Frame of {r}"),
            Action::LeaveOut(r, ..) | Action::SendAnchor(r, ..) => format!("Anchors of {r}"),
            Action::Select(t) => format!("Take in the cut of {}", t.shot),
            Action::RemoveTake(t) => format!("Removed take of {}", t.shot),
            Action::AddSound(u, ..) | Action::AddSoundJob(u, ..) => {
                format!("New sound of {}", under_name(*u))
            }
            Action::RemoveSound(u, _) => format!("Removed sound of {}", under_name(*u)),
            Action::SetSound(u, _) => format!("Sound of {}", under_name(*u)),
            Action::Story(_) => "Story".into(),
            Action::Style(_) => "Style".into(),
            Action::Format(_) => "Format".into(),
            Action::Param { model, key, .. } => format!("{key} of {model}"),
            Action::Model(task, _) => format!("{} model", first_up(task_name(*task))),
            Action::Budget(_) => "Budget".into(),
            Action::AddChapter(t) => format!("New chapter {t}"),
            Action::RenameChapter(n, _) => format!("Title of chapter {n:02}"),
            Action::AddShot(..) => "New shot".into(),
            Action::MoveShot(r, ..) => format!("Moved {r}"),
            Action::DuplicateShot(r) => format!("Copy of {r}"),
            Action::RemoveShot(r) => format!("Deleted {r}"),
            Action::AddElement(n) => format!("New {}", n.kind),
            Action::SaveElement(el) => format!("@{}", el.handle),
            Action::RemoveElement(el) => format!("Deleted @{}", el.handle),
            Action::SetKind(el, _) => format!("Kind of @{}", el.handle),
            Action::AddAnchor(el, _)
            | Action::RemoveAnchor(el, _)
            | Action::SwapAnchors(el, ..) => {
                format!("Anchors of @{}", el.handle)
            }
            Action::ForgetImage(_) => "Forgot a made image".into(),
            Action::KeepImage(_) => "Put back a made image".into(),
            Action::Timeline(_) => "Cut".into(),
            Action::AddTrack(_) => "Music".into(),
        }
    }

    /// Files it rewrites. Files it makes are told by `write` afterwards.
    fn files(&self, p: &Project) -> Vec<PathBuf> {
        match self {
            Action::Set(r, _)
            | Action::AddLine(r, _)
            | Action::ImportLine(r, ..)
            | Action::ImportRecording(r, ..)
            | Action::SetLine(r, ..)
            | Action::RemoveLine(r, _)
            | Action::PickRecording(r, ..)
            | Action::MoveLine(r, ..)
            | Action::AddShotImage(r, _)
            | Action::ShotImageNote(r, ..)
            | Action::AnchorNote(r, ..)
            | Action::LeaveOut(r, ..)
            | Action::SendAnchor(r, ..) => p.shot_path(*r).into_iter().collect(),
            Action::SetFrame(r, _) => {
                let mut out: Vec<PathBuf> = p.shot_path(*r).into_iter().collect();
                if let Ok(s) = p.shot(*r)
                    && let Some(f) = s.frame
                {
                    out.push(p.root.join(f));
                }
                out
            }
            Action::RemoveShotImage(r, i) | Action::ReplaceShotImage(r, i, _) => {
                let mut out: Vec<PathBuf> = p.shot_path(*r).into_iter().collect();
                if let Ok(s) = p.shot(*r)
                    && let Some(img) = s.images.get(*i)
                {
                    out.push(p.root.join(&img.file));
                }
                out
            }
            Action::AddSound(u, ..) | Action::AddSoundJob(u, ..) | Action::SetSound(u, _) => {
                sounds_file(p, *u)
            }
            Action::RemoveSound(u, id) => sounds_file(p, *u)
                .into_iter()
                .chain(p.job(id).map(|j| p.job_dir(j.id).join("job.toml")))
                .collect(),
            Action::DeleteRecording(r, id) => {
                let mut out: Vec<PathBuf> = p.shot_path(*r).into_iter().collect();
                if let Ok(j) = p.job(id) {
                    let dir = p.job_dir(j.id);
                    if j.take.is_none() {
                        tree(&dir, &mut out);
                    } else {
                        out.push(dir.join("job.toml"));
                    }
                }
                out
            }
            // The shot after may be kept on the take it started from.
            Action::Select(t) => p
                .shot_path(t.shot)
                .into_iter()
                .chain(
                    p.next_shot(t.shot)
                        .ok()
                        .flatten()
                        .and_then(|n| p.shot_path(n).ok()),
                )
                .collect(),
            Action::RemoveTake(t) => p
                .shot_path(t.shot)
                .into_iter()
                .chain(t.jobs.iter().map(|j| p.job_dir(j.id).join("job.toml")))
                .collect(),
            Action::RenameChapter(n, _) => p
                .chapter(&n.to_string())
                .map(|c| c.dir.join("chapter.toml"))
                .into_iter()
                .collect(),
            Action::Story(_) => vec![p.root.join("story.md")],
            Action::Style(_) => vec![p.root.join("style.md")],
            Action::Format(_) | Action::Param { .. } | Action::Model(..) | Action::Budget(_) => {
                vec![p.root.join(CONFIG_FILE)]
            }
            Action::SaveElement(el) => vec![p.element_file(el.kind, &el.handle)],
            Action::RemoveAnchor(el, f) => vec![f.clone(), p.element_file(el.kind, &el.handle)],
            Action::RemoveElement(el) => {
                let mut out = vec![p.element_file(el.kind, &el.handle)];
                tree(&p.anchor_dir(el), &mut out);
                out.extend(naming(p, &el.handle));
                out
            }
            Action::SetKind(el, k) => {
                let mut out = vec![p.element_file(el.kind, &el.handle)];
                let dir = p.anchor_dir(el);
                tree(&dir, &mut out);
                let moved = Element {
                    kind: *k,
                    ..el.clone()
                };
                let to = p.anchor_dir(&moved);
                let there: Vec<PathBuf> = out[1..]
                    .iter()
                    .filter_map(|f| f.strip_prefix(&dir).ok().map(|r| to.join(r)))
                    .collect();
                out.push(p.element_file(*k, &el.handle));
                out.extend(there);
                out.extend(naming(p, &el.handle));
                out
            }
            Action::SwapAnchors(el, i, j) => {
                let mut out = vec![p.element_file(el.kind, &el.handle)];
                if let Ok(pairs) = p.anchor_swap(el, *i, *j) {
                    for (a, b) in pairs {
                        out.push(a);
                        out.push(b);
                    }
                }
                out.extend(naming(p, &el.handle));
                out
            }
            Action::ForgetImage(id) | Action::KeepImage(id) => p
                .job(id)
                .map(|j| p.job_dir(j.id).join("job.toml"))
                .into_iter()
                .collect(),
            Action::Timeline(_) | Action::AddTrack(_) => vec![p.root.join(TIMELINE_FILE)],
            Action::MoveShot(r, ..) | Action::RemoveShot(r) => {
                let mut out = p.shot_files(*r).unwrap_or_default();
                out.extend(
                    p.shot_jobs(*r)
                        .unwrap_or_default()
                        .iter()
                        .map(|j| p.job_dir(j.id).join("job.toml")),
                );
                out.push(p.root.join(TIMELINE_FILE));
                out
            }
            Action::DuplicateShot(_) => vec![],
            Action::AddChapter(_)
            | Action::AddShot(..)
            | Action::AddElement(_)
            | Action::AddAnchor(..) => vec![],
        }
    }
}

/// A path as it was or will be.
#[derive(Clone, PartialEq)]
enum State {
    Gone,
    Dir,
    File(Vec<u8>),
}

impl State {
    fn of(path: &Path) -> State {
        if path.is_dir() {
            State::Dir
        } else {
            std::fs::read(path).map_or(State::Gone, State::File)
        }
    }

    fn put(&self, path: &Path) -> std::io::Result<()> {
        match self {
            State::Gone if path.is_dir() => std::fs::remove_dir(path),
            State::Gone => match std::fs::remove_file(path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                r => r,
            },
            State::Dir => std::fs::create_dir_all(path),
            State::File(b) => {
                if let Some(d) = path.parent() {
                    std::fs::create_dir_all(d)?;
                }
                std::fs::write(path, b)
            }
        }
    }
}

/// A path and everything under it, folders before what's in them.
fn tree(path: &Path, out: &mut Vec<PathBuf>) {
    out.push(path.to_path_buf());
    if let Ok(rd) = std::fs::read_dir(path) {
        let mut kids: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        kids.sort();
        for k in kids {
            tree(&k, out);
        }
    }
}

struct Change {
    path: PathBuf,
    before: State,
    after: State,
}

impl Change {
    /// The path as it is now and as it will be once this change is undone, or redone.
    fn ends(&self, back: bool) -> (&State, &State) {
        if back {
            (&self.after, &self.before)
        } else {
            (&self.before, &self.after)
        }
    }
}

/// What one save did, as a whole: undo takes back every file it touched.
struct Step {
    names: Vec<String>,
    changes: Vec<Change>,
}

impl Step {
    fn what(&self) -> String {
        joined(&self.names)
    }

    fn record(&mut self, path: PathBuf, before: State) {
        let after = State::of(&path);
        match self.changes.iter_mut().find(|c| c.path == path) {
            Some(c) => c.after = after,
            None => self.changes.push(Change {
                path,
                before,
                after,
            }),
        }
    }
}

/// What `write` did: the message for the status bar and any paths it made.
struct Done {
    msg: String,
    made: Vec<PathBuf>,
}

impl From<String> for Done {
    fn from(msg: String) -> Done {
        Done { msg, made: vec![] }
    }
}

#[derive(Default)]
pub(crate) struct History {
    undo: Vec<Step>,
    redo: Vec<Step>,
}

impl History {
    pub fn undo_what(&self) -> Option<String> {
        self.undo.last().map(Step::what)
    }

    pub fn redo_what(&self) -> Option<String> {
        self.redo.last().map(Step::what)
    }
}

/// The film's own files as they are: the text ones whole, and which others there are. Jobs
/// (what was made and paid for stays, like the ledger), the cache and git are left out.
#[derive(Default)]
pub(crate) struct Snapshot {
    text: std::collections::HashMap<PathBuf, State>,
    other: std::collections::HashSet<PathBuf>,
}

impl Snapshot {
    pub(crate) fn of(root: &Path) -> Snapshot {
        fn walk(dir: &Path, top: bool, out: &mut Snapshot) {
            let Ok(rd) = std::fs::read_dir(dir) else {
                return;
            };
            for e in rd.flatten() {
                let path = e.path();
                let name = e.file_name();
                let Ok(kind) = e.file_type() else { continue };
                if kind.is_dir() {
                    let skip = top && (name == "jobs" || name == ".shotline" || name == ".git");
                    if !skip {
                        walk(&path, false, out);
                    }
                } else if path.extension().is_some_and(|x| x == "toml" || x == "md") {
                    out.text.insert(path.clone(), State::of(&path));
                } else {
                    out.other.insert(path);
                }
            }
        }
        let mut out = Snapshot::default();
        walk(root, true, &mut out);
        out
    }
}

/// What's typed into the story and style.
#[derive(Default, Clone, PartialEq)]
pub(crate) struct Texts {
    pub story: String,
    pub style: String,
}

impl Form {
    pub fn of(r: ShotRef, s: &Shot, default_duration: f64) -> Form {
        Form {
            shot: Some(r),
            title: s.title.clone(),
            plot: s.plot.clone(),
            prompt: s.prompt.clone(),
            frame_prompt: s.frame_prompt.clone().unwrap_or_default(),
            duration: s.duration.unwrap_or(default_duration),
            transition: s.transition,
            continue_from: s.continue_from.clone(),
            recipe: s.recipe.clone(),
            model: video_model(s),
            resolution: s.model.as_ref().and_then(|m| m.resolution.clone()),
            image_notes: s.images.iter().map(|i| i.note.clone()).collect(),
            anchor_notes: s.anchor_notes.clone(),
            lines: s.lines.iter().map(LineForm::of).collect(),
            new: LineForm::default(),
            adding: false,
        }
    }

    /// What has to be written for the shot on disk to match the form.
    pub(crate) fn changes(&self, r: ShotRef, s: &Shot, default_duration: f64) -> Vec<Action> {
        let mut out = vec![];
        let mut set = |differs: bool, f: Field| {
            if differs {
                out.push(Action::Set(r, f));
            }
        };
        set(self.title != s.title, Field::Title(self.title.clone()));
        set(self.plot != s.plot, Field::Plot(self.plot.clone()));
        set(self.prompt != s.prompt, Field::Prompt(self.prompt.clone()));
        set(
            self.frame_prompt != s.frame_prompt.clone().unwrap_or_default(),
            Field::FramePrompt(self.frame_prompt.clone()),
        );
        set(
            self.duration != s.duration.unwrap_or(default_duration),
            Field::Duration(self.duration),
        );
        set(
            self.transition != s.transition,
            Field::Transition(self.transition),
        );
        set(
            self.continue_from != s.continue_from,
            Field::ContinueFrom(self.continue_from.clone()),
        );
        set(self.recipe != s.recipe, Field::Recipe(self.recipe.clone()));
        set(
            self.model != video_model(s),
            Field::Model(self.model.clone()),
        );
        set(
            self.resolution != s.model.as_ref().and_then(|m| m.resolution.clone()),
            Field::Resolution(self.resolution.clone()),
        );
        for (i, (n, img)) in self.image_notes.iter().zip(&s.images).enumerate() {
            if n.trim() != img.note {
                out.push(Action::ShotImageNote(r, i, n.clone()));
            }
        }
        for (path, n) in &self.anchor_notes {
            let was = s.anchor_notes.get(path).map_or("", |n| n.as_str());
            if n.trim() != was {
                out.push(Action::AnchorNote(r, path.clone(), n.clone()));
            }
        }
        for (i, (f, l)) in self.lines.iter().zip(&s.lines).enumerate() {
            if *f != LineForm::of(l) {
                out.push(Action::SetLine(r, i, f.clone()));
            }
        }
        out
    }
}

impl App {
    pub(crate) fn fill_form(&mut self) {
        let new = std::mem::take(&mut self.form.new);
        let adding = self.form.adding;
        self.form = match self.open() {
            Some((r, s)) => {
                let mut f = Form::of(r, &s, self.project.config.duration);
                if self.form.shot == Some(r) {
                    f.new = new;
                    f.adding = adding;
                }
                f
            }
            None => Form::default(),
        };
        self.texts = Texts {
            story: self.film.story.clone(),
            style: self.film.style.clone(),
        };
        self.timeline_form = self.film.timeline.clone();
        self.element_form = self
            .open_element()
            .map(|el| ElementForm::of(&el))
            .unwrap_or_default();
    }

    /// Writes whatever was typed and not saved yet.
    pub(crate) fn flush(&mut self) {
        let mut acts = vec![];
        if let Some((r, s)) = self.open()
            && self.form.shot == Some(r)
        {
            acts = self.form.changes(r, &s, self.project.config.duration);
        }
        if self.texts.story != self.film.story {
            acts.push(Action::Story(self.texts.story.clone()));
        }
        if self.texts.style != self.film.style {
            acts.push(Action::Style(self.texts.style.clone()));
        }
        if self.timeline_form != self.film.timeline {
            acts.push(Action::Timeline(self.timeline_form.clone()));
        }
        if let Some(el) = self.open_element()
            && self.element_form.handle.as_ref() == Some(&el.handle)
            && self.element_form != ElementForm::of(&el)
        {
            match self.element_form.element(&el) {
                Ok(new) => acts.push(Action::SaveElement(new)),
                Err(e) => {
                    self.error(e.to_string());
                    self.element_form = ElementForm::of(&el);
                }
            }
        }
        self.apply(acts);
    }

    /// Writes the actions as one step of the undo history.
    pub(crate) fn apply(&mut self, acts: Vec<Action>) {
        let mut step = Step {
            names: vec![],
            changes: vec![],
        };
        for a in acts {
            let name = a.name();
            let files: Vec<(PathBuf, State)> = a
                .files(&self.project)
                .into_iter()
                .map(|f| {
                    let s = State::of(&f);
                    (f, s)
                })
                .collect();
            let added = matches!(a, Action::AddLine(..) | Action::ImportLine(..));
            match self.write(a) {
                Ok(done) => {
                    for (f, before) in files {
                        step.record(f, before);
                    }
                    let mut made = vec![];
                    for m in &done.made {
                        tree(m, &mut made);
                    }
                    for m in made {
                        step.record(m, State::Gone);
                    }
                    if !step.names.contains(&name) {
                        step.names.push(name);
                    }
                    self.info(done.msg);
                    if added {
                        self.form.new.text.clear();
                        self.form.new.at.clear();
                        self.form.adding = false;
                    }
                    self.reload();
                }
                Err(e) => {
                    self.error(e.to_string());
                    // Back to what's on disk, or a bad value would be retried every frame.
                    let new = self.form.new.clone();
                    self.fill_form();
                    self.form.new = new;
                }
            }
        }
        step.changes.retain(|c| c.before != c.after);
        if !step.changes.is_empty() {
            self.history.undo.push(step);
            self.history.redo.clear();
        }
    }

    /// Makes what changed in the film's files since `before` one step to undo, named `name`:
    /// for work done outside the app's own edits, like an agent run.
    pub(crate) fn record_outside(&mut self, name: String, before: Snapshot) {
        let after = Snapshot::of(&self.project.root);
        let mut text = after.text;
        let mut step = Step {
            names: vec![name],
            changes: vec![],
        };
        for (path, was) in before.text {
            let now = text.remove(&path).unwrap_or(State::Gone);
            if was != now {
                step.changes.push(Change {
                    path,
                    before: was,
                    after: now,
                });
            }
        }
        // What's left is new; pictures and sounds it added go on undo too.
        let new = text.into_iter().chain(
            after
                .other
                .into_iter()
                .filter(|p| !before.other.contains(p))
                .map(|p| {
                    let s = State::of(&p);
                    (p, s)
                }),
        );
        for (path, now) in new {
            step.changes.push(Change {
                path,
                before: State::Gone,
                after: now,
            });
        }
        if !step.changes.is_empty() {
            self.history.undo.push(step);
            self.history.redo.clear();
        }
    }

    pub(crate) fn undo(&mut self) {
        if self.tab == crate::Tab::Cut && self.cut_undo.is_some() {
            self.cut_undo_asked = true;
            return;
        }
        self.travel(true);
    }

    pub(crate) fn redo(&mut self) {
        self.travel(false);
    }

    fn travel(&mut self, back: bool) {
        self.flush();
        let from = if back {
            &mut self.history.undo
        } else {
            &mut self.history.redo
        };
        let Some(step) = from.pop() else { return };
        match restore(&step, back) {
            Ok(()) => {
                let done = if back { "undid" } else { "redid" };
                self.info(format!("{done} {}", step.what()));
                let to = if back {
                    &mut self.history.redo
                } else {
                    &mut self.history.undo
                };
                to.push(step);
            }
            // The step is dropped: the files moved on without it.
            Err(e) => self.error(e.to_string()),
        }
        if self.shot.is_some_and(|r| self.project.shot(r).is_err()) {
            self.shot = None;
        }
        self.reload();
    }

    fn write(&mut self, a: Action) -> anyhow::Result<Done> {
        let p = &self.project;
        Ok(match a {
            Action::Set(r, f) => {
                let mut s = p.shot(r)?;
                match f {
                    Field::Title(t) => s.title = t.trim().to_string(),
                    Field::Plot(t) => s.plot = t,
                    Field::Prompt(t) => s.prompt = t,
                    Field::FramePrompt(t) => s.frame_prompt = (!t.trim().is_empty()).then_some(t),
                    Field::Duration(d) => {
                        if d.is_nan() || d <= 0.0 {
                            anyhow::bail!("a shot is longer than 0 seconds");
                        }
                        s.duration = Some(d);
                    }
                    Field::Transition(t) => s.transition = t,
                    Field::ContinueFrom(t) => s.continue_from = t,
                    Field::Recipe(rc) => s.recipe = rc,
                    Field::Model(m) => s.set_video_model(m),
                    Field::Resolution(r) => s.set_resolution(r),
                }
                p.save_shot(r, &s)?;
                format!("{r} saved").into()
            }
            Action::AddLine(r, l) => {
                let s = p.add_line(r, &l.who, &l.text, l.at()?)?;
                format!("{r} has {} lines", s.lines.len()).into()
            }
            Action::ImportLine(r, l, file) => {
                let at = l.at()?;
                let job = p.import_recording(r, &l.who, &l.text, &file)?;
                let s = match p.add_line(r, &l.who, &l.text, at) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = std::fs::remove_dir_all(p.job_dir(job.id));
                        return Err(e.into());
                    }
                };
                p.set_line_audio(r, s.lines.len() - 1, Some(&job))?;
                Done {
                    msg: format!(
                        "{r} has {} lines, the last sending {}",
                        s.lines.len(),
                        file.file_name().unwrap_or_default().to_string_lossy()
                    ),
                    made: vec![p.job_dir(job.id)],
                }
            }
            Action::ImportRecording(r, i, file) => {
                let l = p
                    .shot(r)?
                    .lines
                    .get(i)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("{r} has no line {}", i + 1))?;
                let job = p.import_recording(r, &l.who, &l.text, &file)?;
                p.set_line_audio(r, i, Some(&job))?;
                Done {
                    msg: format!(
                        "line {} of {r} sends {}",
                        i + 1,
                        file.file_name().unwrap_or_default().to_string_lossy()
                    ),
                    made: vec![p.job_dir(job.id)],
                }
            }
            Action::AddSound(u, file, at) => {
                let job = p.add_sound(u, &file, at)?;
                Done {
                    msg: format!(
                        "{} over {}",
                        file.file_name().unwrap_or_default().to_string_lossy(),
                        under_name(u)
                    ),
                    made: vec![p.job_dir(job.id)],
                }
            }
            Action::AddSoundJob(u, job, at) => {
                p.add_sound_job(u, &job, at)?;
                format!("a sound over {}", under_name(u)).into()
            }
            Action::RemoveSound(u, id) => {
                p.remove_sound(u, &id)?;
                format!("a sound off {}", under_name(u)).into()
            }
            Action::SetSound(u, ts) => {
                p.set_sound(u, &ts)?;
                format!("a sound over {} changed", under_name(u)).into()
            }
            Action::SetLine(r, i, l) => {
                let had = p.shot(r)?.lines.get(i).and_then(|x| x.audio.clone());
                let s = p.set_line(r, i, &l.who, &l.text, l.at()?)?;
                if had.is_some() && s.lines[i].audio.is_none() {
                    format!(
                        "line {} of {r} is @{}'s now; the recording it had isn't used (undo \
                         brings it back)",
                        i + 1,
                        l.who
                    )
                    .into()
                } else {
                    format!("{r} saved").into()
                }
            }
            Action::PickRecording(r, i, id) => {
                let job = match id {
                    Some(id) => Some(p.job(&id)?),
                    None => None,
                };
                p.set_line_audio(r, i, job.as_ref())?;
                match job {
                    Some(_) => format!("line {} of {r} sends the recording picked", i + 1),
                    None => format!("line {} of {r} is recorded with each take", i + 1),
                }
                .into()
            }
            Action::DeleteRecording(r, id) => {
                let j = p.job(&id)?;
                p.discard_recording(&id)?;
                let mut s = p.shot(r)?;
                for l in &mut s.lines {
                    if l.audio.as_deref() == Some(j.id.to_string().as_str()) {
                        l.audio = None;
                    }
                }
                p.save_shot(r, &s)?;
                format!("recording \"{}\" deleted", j.prompt.unwrap_or_default()).into()
            }
            Action::MoveLine(r, from, to) => {
                p.move_line(r, from, to)?;
                format!("line {} of {r} moved to {}", from + 1, to + 1).into()
            }
            Action::RemoveLine(r, i) => {
                p.remove_line(r, i)?;
                format!("line {} of {r} removed", i + 1).into()
            }
            Action::Select(t) => {
                let t = p.select_take(t.shot, &t.number.to_string())?;
                // Kept for Browse existing, and for the shot after if it continues from this one.
                let video = t
                    .output()
                    .and_then(|j| j.outputs.first().map(|f| p.job_dir(j.id).join(f)));
                let last = p.last_frame(&t).filter(|f| !f.is_file());
                let mut said = format!("{t} selected");
                if let Some(next) = p.next_shot(t.shot)?
                    && p.shot(next)?.transition == Transition::Continue
                    && let Some(from) = p.continued_take(next)?
                    && from.id != t.id
                {
                    said += &format!("; {next} still starts on {from}'s last frame");
                }
                if let (Some(ff), Some(v), Some(png)) = (&self.ff, video, last)
                    && let Err(e) = ff.last_frame(&v, &png)
                {
                    said += &format!("; can't take its last frame: {e}");
                }
                said.into()
            }
            Action::RemoveTake(t) => {
                let t = p.remove_take(t.shot, &t.number.to_string())?;
                format!("{t} removed").into()
            }
            Action::MoveShot(r, chapter, index) => {
                let to = p.move_shot(r, &chapter.to_string(), index)?;
                let made = made_shot(p, to);
                if self.shot == Some(r) {
                    self.shot = Some(to);
                }
                Done {
                    msg: if to == r {
                        format!("{r} is there already")
                    } else {
                        format!("{r} is {to} now")
                    },
                    made,
                }
            }
            Action::DuplicateShot(r) => {
                let to = p.duplicate_shot(r)?;
                let made = made_shot(p, to);
                self.shot = Some(to);
                Done {
                    msg: format!("{to} is a copy of {r}"),
                    made,
                }
            }
            Action::RemoveShot(r) => {
                p.remove_shot(r)?;
                if self.shot == Some(r) {
                    self.shot = None;
                }
                format!("{r} deleted; its takes stay in the ledger").into()
            }
            Action::Story(t) => {
                std::fs::write(p.root.join("story.md"), t)?;
                "story saved".to_string().into()
            }
            Action::Style(t) => {
                std::fs::write(p.root.join("style.md"), t)?;
                "style saved".to_string().into()
            }
            Action::Format(f) => {
                Project::open(&p.root)?.set_format(&f)?;
                format!("shots are now made at {} {}", f.aspect, f.resolution).into()
            }
            Action::Param {
                plugin,
                model,
                key,
                value,
            } => {
                let said = value.as_ref().map(|v| v.to_string());
                Project::open(&p.root)?.set_param(&plugin, &model, &key, value)?;
                match said {
                    Some(v) => format!("{model}: {key} = {v}"),
                    None => format!("{model}: {key} back to the default"),
                }
                .into()
            }
            Action::Model(task, to) => {
                Project::open(&p.root)?.set_model(task, to.as_ref())?;
                match to {
                    Some(m) => format!("{} with {} · {}", task_name(task), m.plugin, m.model),
                    None => format!("no {} model of its own", task_name(task)),
                }
                .into()
            }
            Action::Budget(b) => {
                Project::open(&p.root)?.set_budget(&b)?;
                String::from("the budget is saved").into()
            }
            Action::RenameChapter(n, t) => {
                let c = p.rename_chapter(&n.to_string(), &t)?;
                format!("chapter {} is now {}", c.id(), c.title).into()
            }
            Action::AddChapter(t) => {
                let c = p.add_chapter(t.trim())?;
                Done {
                    msg: format!("added chapter {}", c.id()),
                    made: vec![c.dir],
                }
            }
            Action::AddShot(chapter, after) => {
                let r = p.add_shot(&chapter.to_string(), after, Shot::default())?;
                let made = vec![p.shot_path(r)?];
                self.shot = Some(r);
                Done {
                    msg: format!("added {r}"),
                    made,
                }
            }
            Action::SaveElement(el) => {
                let was = p.element(&el.handle)?.voice;
                p.save_element(&el)?;
                // Lines recorded before keep the voice they were made with.
                if was.is_some() && was != el.voice {
                    let mut old = vec![];
                    for (r, s) in p.shots(None)? {
                        for (i, l) in s.lines.iter().enumerate() {
                            if l.who == el.handle && l.audio.is_some() {
                                old.push((r, i, l.text.clone()));
                            }
                        }
                    }
                    self.old_voice = (!old.is_empty()).then(|| (el.handle.clone(), old, false));
                }
                format!("@{} saved", el.handle).into()
            }
            Action::AddElement(n) => {
                let handle = Some(n.handle.trim()).filter(|h| !h.is_empty());
                let el = p.add_element(n.kind, n.name.trim(), handle, "")?;
                self.element = Some(el.handle.clone());
                Done {
                    msg: format!("added @{}", el.handle),
                    made: vec![p.element_file(el.kind, &el.handle)],
                }
            }
            Action::AddAnchor(el, file) => {
                let dir = p.anchor_dir(&el);
                let new_dir = !dir.exists();
                let dest = p.add_anchor(&el.handle, &file)?;
                Done {
                    msg: format!("@{} has {}", el.handle, p.rel(&dest)),
                    made: vec![if new_dir { dir } else { dest }],
                }
            }
            Action::RemoveElement(el) => {
                p.remove_element(&el.handle)?;
                if self.element.as_deref() == Some(el.handle.as_str()) {
                    self.element = None;
                }
                format!("@{} deleted; undo brings it back", el.handle).into()
            }
            Action::SetKind(el, k) => {
                let new = p.set_kind(&el.handle, k)?;
                let voice = if el.voice.is_some() && new.voice.is_none() {
                    ", without its voice"
                } else {
                    ""
                };
                format!("@{} is a {k} now{voice}", el.handle).into()
            }
            Action::SwapAnchors(el, i, j) => {
                p.swap_anchors(&el.handle, i, j)?;
                format!("@{}'s anchor {} is now {}", el.handle, i + 1, j + 1).into()
            }
            Action::RemoveAnchor(el, file) => {
                p.remove_anchor(&el.handle, &file)?;
                format!("{} taken off @{}", p.rel(&file), el.handle).into()
            }
            Action::AddShotImage(r, file) => {
                let dir = p.shot_image_dir(r)?;
                let new_dir = !dir.exists();
                let dest = p.add_shot_image(r, &file, "")?;
                Done {
                    msg: format!("{r} has {}", p.rel(&dest)),
                    made: vec![if new_dir { dir } else { dest }],
                }
            }
            Action::ForgetImage(id) => {
                let j = p.job(&id)?;
                p.set_discarded(j.id, true)?;
                "image thrown out; undo brings it back".to_string().into()
            }
            Action::KeepImage(id) => {
                let j = p.job(&id)?;
                p.set_discarded(j.id, false)?;
                "image put back".to_string().into()
            }
            Action::ReplaceShotImage(r, i, file) => {
                let dest = p.replace_shot_image(r, i, &file)?;
                Done {
                    msg: format!(
                        "picture {} of {r} replaced; undo brings the old one back",
                        i + 1
                    ),
                    made: vec![dest],
                }
            }
            Action::RemoveShotImage(r, i) => {
                let img = p.remove_shot_image(r, i)?;
                format!("{} taken off {r}", img.file).into()
            }
            Action::AnchorNote(r, path, note) => {
                let mut s = p.shot(r)?;
                match note.trim() {
                    "" => s.anchor_notes.remove(&path),
                    n => s.anchor_notes.insert(path.clone(), n.to_string()),
                };
                p.save_shot(r, &s)?;
                format!("note on {path} saved").into()
            }
            Action::ShotImageNote(r, i, note) => {
                p.set_shot_image_note(r, i, &note)?;
                format!("{r} saved").into()
            }
            Action::SetFrame(r, file) => match p.set_frame(r, file.as_deref())? {
                Some(dest) => Done {
                    msg: format!("{r} starts on {}", p.rel(&dest)),
                    made: vec![dest],
                },
                None => format!("{r} has no storyboard frame now").into(),
            },
            Action::LeaveOut(r, anchor, out) => {
                let mut s = p.shot(r)?;
                s.leave_out.retain(|a| *a != anchor);
                if out {
                    s.leave_out.push(anchor.clone());
                }
                // An element only attached for its pictures goes once none are left.
                let named = shotline_core::handle::unique(&s.prompt);
                for h in s.elements.clone() {
                    if named.contains(&h) {
                        continue;
                    }
                    let all: Vec<_> = p
                        .anchors(&p.element(&h)?)?
                        .iter()
                        .map(|a| p.rel(a))
                        .collect();
                    if all.iter().all(|a| s.leave_out.contains(a)) {
                        s.elements.retain(|e| *e != h);
                        s.leave_out.retain(|a| !all.contains(a));
                    }
                }
                p.save_shot(r, &s)?;
                let what = if out { "left out of" } else { "put back in" };
                format!("{anchor} {what} {r}").into()
            }
            Action::SendAnchor(r, handle, anchor) => {
                let mut s = p.shot(r)?;
                let named = shotline_core::handle::unique(&s.prompt).contains(&handle)
                    || s.elements.contains(&handle);
                if !named {
                    s.elements.push(handle.clone());
                    for a in p.anchors(&p.element(&handle)?)? {
                        let a = p.rel(&a);
                        if a != anchor && !s.leave_out.contains(&a) {
                            s.leave_out.push(a);
                        }
                    }
                }
                s.leave_out.retain(|a| *a != anchor);
                p.save_shot(r, &s)?;
                format!("{anchor} sent with {r}").into()
            }
            Action::Timeline(t) => {
                p.save_timeline(&t)?;
                "cut saved".to_string().into()
            }
            Action::AddTrack(file) => {
                let mut made = vec![];
                let rel = if file.starts_with(&p.root) {
                    p.rel(&file)
                } else {
                    let dir = p.root.join("music");
                    if !dir.exists() {
                        std::fs::create_dir_all(&dir)?;
                        made.push(dir.clone());
                    }
                    let name = file.file_name().context("not a file")?;
                    let mut dest = dir.join(name);
                    let stem = Path::new(name)
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy();
                    let ext = Path::new(name)
                        .extension()
                        .unwrap_or_default()
                        .to_string_lossy();
                    let mut n = 2;
                    while dest.exists() {
                        dest = dir.join(format!("{stem}-{n}.{ext}"));
                        n += 1;
                    }
                    std::fs::copy(&file, &dest)?;
                    if made.is_empty() {
                        made.push(dest.clone());
                    }
                    p.rel(&dest)
                };
                let mut t = p.timeline()?;
                t.tracks.push(Track {
                    file: rel.clone(),
                    at: 0.0,
                    volume: 1.0,
                });
                p.save_timeline(&t)?;
                Done {
                    msg: format!("{rel} plays over the cut"),
                    made,
                }
            }
        })
    }
}

fn restore(step: &Step, back: bool) -> anyhow::Result<()> {
    // Something else, like the co-director over MCP, may have changed a file since; don't write
    // over that.
    for c in &step.changes {
        let (now, then) = c.ends(back);
        let moved = State::of(&c.path) != *now
            // A folder only goes if nothing else was put in it.
            || (*then == State::Gone
                && *now == State::Dir
                && std::fs::read_dir(&c.path)?
                    .flatten()
                    .any(|e| !step.changes.iter().any(|c| c.path == e.path())));
        if moved {
            anyhow::bail!("{} was changed outside the app since", joined(&step.names));
        }
    }
    let mut changes: Vec<&Change> = step.changes.iter().collect();
    if back {
        changes.reverse();
    }
    // Folders are made before what goes in them, and emptied before they go.
    changes.sort_by_key(|c| {
        let depth = c.path.components().count();
        match c.ends(back).1 {
            State::Gone => (1, usize::MAX - depth),
            _ => (0, depth),
        }
    });
    for c in changes {
        c.ends(back).1.put(&c.path)?;
    }
    Ok(())
}

/// The shot files of shots that send or give lines to `handle`.
fn naming(p: &Project, handle: &str) -> Vec<PathBuf> {
    p.shots_naming(handle)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| p.shot_path(r).ok())
        .collect()
}

/// What a new or moved shot made, for undo: its files beside the toml, and its pictures' folder.
fn made_shot(p: &Project, r: ShotRef) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = p
        .shot_files(r)
        .unwrap_or_default()
        .into_iter()
        .filter(|f| f.parent() == p.shot_path(r).ok().as_deref().and_then(Path::parent))
        .collect();
    out.extend(p.shot_image_dir(r).ok().filter(|d| d.is_dir()));
    out
}

/// The shot's own video model, when it has both halves of one.
fn video_model(s: &Shot) -> Option<(String, String)> {
    let m = s.model.as_ref()?;
    Some((m.plugin.clone()?, m.id.clone()?))
}

/// What a job is called in messages and on the Default Models page.
pub(crate) fn task_name(t: Task) -> &'static str {
    match t {
        Task::Translate => "translating",
        Task::Draft => "drafting",
        Task::Voice => "voice",
        Task::Image => "image",
        Task::Video => "video",
        Task::LipSync => "lip sync",
        Task::Assistant => "agent",
    }
}

/// "Plot of 01-010" and "Prompt of 01-010" as "Plot and Prompt of 01-010".
fn joined(names: &[String]) -> String {
    let of = |n: &String| {
        n.split_once(" of ")
            .map(|(a, b)| (a.to_string(), b.to_string()))
    };
    let parts: Option<Vec<(String, String)>> = names.iter().map(of).collect();
    match parts {
        Some(p) if p.len() > 1 && p.iter().all(|(_, b)| *b == p[0].1) => {
            let heads: Vec<&str> = p.iter().map(|(a, _)| a.as_str()).collect();
            format!("{} of {}", heads.join(" and "), p[0].1)
        }
        _ => names.join(" and "),
    }
}

pub(crate) fn first_up(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

fn under_name(u: Under) -> String {
    u.shot().map_or("a bridge".into(), |r| r.to_string())
}

/// The shot or bridge file that lists a take's sounds.
fn sounds_file(p: &Project, u: Under) -> Vec<PathBuf> {
    match u {
        Under::Take(r, _) => p.shot_path(r).into_iter().collect(),
        Under::Bridge(b, _) => vec![p.bridge_file(b)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_starts() {
        let at = |s: &str| {
            LineForm {
                at: s.into(),
                ..LineForm::default()
            }
            .at()
        };
        assert_eq!(at("").unwrap(), None);
        assert_eq!(at(" next ").unwrap(), None);
        assert_eq!(at("2.5").unwrap(), Some(2.5));
        assert_eq!(at("3 s").unwrap(), Some(3.0));
        assert!(at("soon").is_err());
    }
}
