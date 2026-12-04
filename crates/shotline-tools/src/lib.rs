//! The co-director's tools: what `shotline mcp` serves and the app's agent calls. Each one is a
//! `shotline` command; `plan` turns a call into its arguments.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod agent;

/// How the co-director works, sent as the MCP server's instructions and the agent's system prompt.
pub const CO_DIRECTOR: &str = include_str!("../../../agent/CO_DIRECTOR.md");

/// Said after a price when nothing was spent.
pub const NOT_CONFIRMED: &str = "Nothing was spent. Show the user this price and call again with \
                                 confirm: true only once they agree to it.";

pub struct ToolDef {
    pub name: &'static str,
    pub about: &'static str,
    /// JSON Schema for the arguments, an object.
    pub schema: serde_json::Map<String, Value>,
    /// It can spend money, and takes `confirm`.
    pub spends: bool,
}

/// What a call does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Plan {
    /// `shotline init <dir> ...` in the folder the server started in; the film is `dir` after.
    Init { dir: String, args: Vec<String> },
    /// Works in this film folder from now on; nothing runs.
    Open { dir: String },
    /// `shotline <args>` in the open film.
    Run {
        args: Vec<String>,
        /// Some when it spends: whether the call said `confirm`. Without it, the command is
        /// answered no at its prompt, so it only says the price.
        spend: Option<bool>,
    },
}

impl Plan {
    fn run(args: Vec<String>) -> Plan {
        Plan::Run { args, spend: None }
    }

    fn spend(args: Vec<String>, confirm: bool) -> Plan {
        Plan::Run {
            args,
            spend: Some(confirm),
        }
    }
}

fn opt(args: &mut Vec<String>, flag: &str, v: Option<impl ToString>) {
    if let Some(v) = v {
        args.push(flag.into());
        args.push(v.to_string());
    }
}

fn a<const N: usize>(xs: [&str; N]) -> Vec<String> {
    xs.iter().map(|s| s.to_string()).collect()
}

fn flag(args: &mut Vec<String>, on: bool, flag: &str) {
    if on {
        args.push(flag.into());
    }
}

fn settings(map: &BTreeMap<String, Value>, flag: &str, args: &mut Vec<String>) {
    for (k, v) in map {
        let v = match v {
            Value::String(s) => s.clone(),
            v => v.to_string(),
        };
        args.push(flag.into());
        args.push(format!("{k}={v}"));
    }
}

/// Tools that take nothing.
#[derive(Deserialize, JsonSchema)]
pub struct Nothing {}

#[derive(Deserialize, JsonSchema)]
pub struct Dir {
    /// Folder path; relative paths are from the folder the server was started in
    dir: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct Init {
    dir: String,
    /// Film name (default: the folder name)
    name: Option<String>,
    /// Shape of every shot (default 9:16 vertical); 16:9 for YouTube
    aspect: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct Doc {
    /// New contents, replacing the whole file. Leave out to read it.
    text: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct FormatArgs {
    /// Shape of every shot: 9:16 vertical (Reels, vertical drama), 16:9 wide (YouTube), 1:1…
    aspect: Option<String>,
    /// As the video model names it, e.g. 768P or 1080P
    resolution: Option<String>,
    /// Seconds, for shots that don't set their own
    duration: Option<f64>,
    plugin: Option<String>,
    model: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct ElementAdd {
    /// cast, set or prop
    kind: String,
    name: String,
    /// @handle used in prompts (default: from the name)
    handle: Option<String>,
    description: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct Anchor {
    handle: String,
    /// Image file, relative to the project folder
    file: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct MakeAnchor {
    handle: String,
    /// Added to the element's description, e.g. "side view, full body"
    prompt: Option<String>,
    /// Image plugin and model instead of [image] in shotline.toml
    plugin: Option<String>,
    model: Option<String>,
    /// More images to go along: files (relative to the project folder) or http(s) URLs. The
    /// prompt names them Image 1, Image 2… after the element's own anchors.
    #[serde(default)]
    refs: Vec<String>,
    /// Leave the element's own anchors out
    #[serde(default)]
    no_anchors: bool,
    /// e.g. 1:1 for a face, 16:9 for a set; instead of [image] in shotline.toml
    aspect: Option<String>,
    /// e.g. 1K or 2K, for models that have a choice
    resolution: Option<String>,
    /// Put a prompt that isn't English into English with the text model first (a small extra
    /// spend, in the price)
    #[serde(default)]
    translate: bool,
    /// Keep only faces and hair from the reference images, so the clothes can change (other
    /// outfits of the same person)
    #[serde(default)]
    any_outfit: bool,
    /// Spend the money. Only after the user agreed to the price.
    #[serde(default)]
    confirm: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct ShotImage {
    /// e.g. 01-010
    shot: String,
    /// Add this image (relative to the project folder)
    file: Option<String>,
    /// Make one with the image model from `prompt`; elements it names as @handles send their
    /// anchors along
    #[serde(default)]
    generate: bool,
    prompt: Option<String>,
    /// What it shows; the video prompt gets "Image 3: <note>."
    note: Option<String>,
    /// Images to go along when making one, instead of the named elements' anchors
    #[serde(default)]
    refs: Vec<String>,
    aspect: Option<String>,
    resolution: Option<String>,
    #[serde(default)]
    translate: bool,
    /// Keep only faces and hair from the reference images, so the clothes can change
    #[serde(default)]
    any_outfit: bool,
    plugin: Option<String>,
    model: Option<String>,
    /// Take image n (from 1) off the shot
    remove: Option<usize>,
    /// Change image n's note to `note`
    edit: Option<usize>,
    /// Spend the money. Only after the user agreed to the price.
    #[serde(default)]
    confirm: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct Frame {
    /// e.g. 01-010
    shot: String,
    /// Use this image (relative to the project folder) instead of making one
    file: Option<String>,
    /// Remove the shot's frame
    #[serde(default)]
    clear: bool,
    /// Images to go along instead of the shot's references: files or http(s) URLs
    #[serde(default)]
    refs: Vec<String>,
    /// Send no reference images at all
    #[serde(default)]
    no_refs: bool,
    /// e.g. 1:1 or 9:16, instead of the shot's
    aspect: Option<String>,
    /// e.g. 1K or 2K, for models that have a choice
    resolution: Option<String>,
    /// Put the frame prompt into English with the text model first, if it isn't
    #[serde(default)]
    translate: bool,
    /// Keep only faces and hair from the reference images, so the clothes can change
    #[serde(default)]
    any_outfit: bool,
    plugin: Option<String>,
    model: Option<String>,
    /// Spend the money. Only after the user agreed to the price.
    #[serde(default)]
    confirm: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct Voice {
    handle: String,
    plugin: String,
    model: Option<String>,
    voice_id: Option<String>,
    /// Voice settings passed to the plugin, e.g. {"stability": 0.5}
    #[serde(default)]
    settings: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize, JsonSchema)]
pub struct Title {
    title: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct ChapterRename {
    /// Chapter number, e.g. 1
    chapter: String,
    title: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct ShotAdd {
    /// Chapter number, e.g. 1
    chapter: String,
    /// Insert after this shot number (e.g. 010) instead of at the end
    after: Option<String>,
    title: Option<String>,
    /// What happens, for people
    plot: Option<String>,
    /// What the model is asked for; mention elements as @handle
    prompt: String,
    /// Seconds (default: the project's)
    duration: Option<f64>,
    /// cut, or continue to start on the previous shot's last frame
    transition: Option<String>,
    plugin: Option<String>,
    model: Option<String>,
    /// How lines are spoken: "spoken" (the video model lip syncs them), "lip-synced" (lip
    /// synced after), a recipe from shotline.toml, or "" for not at all
    recipe: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct ShotSet {
    /// e.g. 01-010
    shot: String,
    title: Option<String>,
    plot: Option<String>,
    prompt: Option<String>,
    /// What the storyboard frame is made from instead of the prompt; "" clears it
    frame_prompt: Option<String>,
    duration: Option<f64>,
    transition: Option<String>,
    /// For a continue shot: the take number of the shot before whose last frame it starts on,
    /// instead of the one it has. Selecting another take of that shot doesn't move it.
    continue_from: Option<String>,
    /// How lines are spoken: "spoken" (the video model lip syncs them), "lip-synced" (lip
    /// synced after), a recipe from shotline.toml, or "" for not at all
    recipe: Option<String>,
    /// Video model instead of the film's (see plugin_ls); "" goes back to the film's
    model: Option<String>,
    /// The model's plugin (default: the film's)
    plugin: Option<String>,
    /// Anchors of named elements not to send with this shot, e.g. elements/cast/paka/02.png
    #[serde(default)]
    leave_out: Vec<String>,
    /// Left out anchors to send again
    #[serde(default)]
    put_back: Vec<String>,
    /// Instead of the film's; "" goes back to the film's
    resolution: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct Line {
    shot: String,
    /// @handle of the cast member
    who: String,
    text: String,
    /// Seconds into the shot it starts (default: after the line before)
    at: Option<f64>,
}

#[derive(Deserialize, JsonSchema)]
pub struct Say {
    shot: String,
    /// The line, from 1
    line: usize,
    /// Only list what's recorded of it
    #[serde(default)]
    ls: bool,
    /// Send recording n (from ls) with the takes instead of making one
    #[serde(rename = "use")]
    pick: Option<usize>,
    /// Record it fresh with each take again
    #[serde(default)]
    fresh: bool,
    /// Spend the money. Only after the user agreed to the price.
    #[serde(default)]
    confirm: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct Chapter {
    /// Only this chapter
    chapter: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct ShotId {
    /// e.g. 01-010
    shot: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct Target {
    /// A shot (01-010) or a whole chapter (1)
    target: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct Take {
    shot: String,
    /// Reuse the steps before this one from an earlier take
    from_step: Option<usize>,
    /// Which take to reuse from (default: the latest)
    of: Option<String>,
    /// Put the prompt into English with the text model first, if it isn't; kept with the shot
    #[serde(default)]
    translate: bool,
    /// Spend the money. Only after the user agreed to the price.
    #[serde(default)]
    confirm: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct Run {
    /// Operation, e.g. video.upscale
    op: String,
    plugin: String,
    model: String,
    prompt: Option<String>,
    duration: Option<f64>,
    /// Named input files relative to the project folder, e.g. {"video": "jobs/x/out.mp4"}
    #[serde(default)]
    inputs: BTreeMap<String, String>,
    /// Reference files relative to the project folder
    #[serde(default)]
    refs: Vec<String>,
    /// Plugin parameters, e.g. {"seed": 7}
    #[serde(default)]
    params: BTreeMap<String, serde_json::Value>,
    /// Spend the money. Only after the user agreed to the price.
    #[serde(default)]
    confirm: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct Select {
    shot: String,
    /// Take number, e.g. 3
    take: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct Render {
    /// Output file relative to the project folder (default: renders/<time>.mp4)
    output: Option<String>,
    /// Set false to skip colour matching
    colormatch: Option<bool>,
    /// Crossfade at each join in seconds
    xfade: Option<f64>,
}

#[derive(Deserialize, JsonSchema)]
pub struct Cost {
    /// chapter, shot, take, op, plugin or day
    by: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct PluginName {
    name: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct MaybePlugin {
    name: Option<String>,
}

fn schema<T: JsonSchema>() -> serde_json::Map<String, Value> {
    let s = schemars::generate::SchemaSettings::draft2020_12()
        .into_generator()
        .into_root_schema_for::<T>();
    match serde_json::to_value(s) {
        Ok(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    }
}

fn def<T: JsonSchema>(name: &'static str, about: &'static str) -> ToolDef {
    ToolDef {
        name,
        about,
        schema: schema::<T>(),
        spends: false,
    }
}

fn paid<T: JsonSchema>(name: &'static str, about: &'static str) -> ToolDef {
    ToolDef {
        spends: true,
        ..def::<T>(name, about)
    }
}

/// Every tool, in the order they're listed.
pub fn tools() -> Vec<ToolDef> {
    vec![
        def::<Init>(
            "init",
            "Create a new film folder and work in it from now on.",
        ),
        def::<Dir>(
            "open_project",
            "Work in this existing film folder from now on.",
        ),
        def::<Doc>(
            "story",
            "Read story.md (logline, world, synopsis), or replace it with `text`.",
        ),
        def::<FormatArgs>(
            "format",
            "The shape, resolution, shot length and video model every shot is made at. Leave all \
             out to read them. Agree the shape with the user before the first take: takes keep \
             theirs.",
        ),
        def::<Doc>(
            "style",
            "Read style.md (the film's look, camera and lens notes; goes into every prompt), or \
             replace it with `text`.",
        ),
        def::<ElementAdd>("element_add", "Add a cast member, set or prop."),
        def::<Anchor>(
            "element_anchor",
            "Add an anchor image to an element, so the model keeps its look.",
        ),
        paid::<MakeAnchor>(
            "element_anchor_generate",
            "Make a new anchor image of an element with the image model, from its description, \
             the anchors it already has and any other reference images given. SPENDS MONEY. \
             Without confirm it only shows the price.",
        ),
        paid::<ShotImage>(
            "shot_image",
            "A shot's own pictures, sent to the video model after the anchors of the elements it \
             names, e.g. a place or a prop that isn't an element. Adds one from a file, makes one \
             with the image model (SPENDS MONEY; without confirm it only shows the price), removes \
             one, changes a note, or with nothing else lists them.",
        ),
        paid::<Frame>(
            "frame",
            "Give a shot a storyboard frame for its video to start on: made by the image model \
             (SPENDS MONEY; without confirm it only shows the price), or from a file, or cleared. \
             Continue shots start on the shot before instead.",
        ),
        def::<Voice>(
            "element_voice",
            "Give a cast member a voice for their lines.",
        ),
        def::<Nothing>(
            "element_ls",
            "List cast, sets and props with their anchors.",
        ),
        def::<Title>("chapter_add", "Add a chapter."),
        def::<ChapterRename>("chapter_rename", "Change a chapter's title."),
        def::<Nothing>("chapter_ls", "List chapters."),
        def::<ShotAdd>(
            "shot_add",
            "Add a shot to a chapter. Shots are numbered 010, 020, ... so there's room to insert.",
        ),
        def::<ShotSet>(
            "shot_set",
            "Change a shot's title, plot, prompt, frame prompt, duration, transition, recipe, or \
             the video model and resolution it's made with instead of the film's.",
        ),
        def::<Line>("shot_line", "Add a line of dialogue to a shot."),
        paid::<Say>(
            "shot_say",
            "Record one line on its own, to hear it before a take; takes then send it instead of \
             recording it again. SPENDS MONEY when recording. Without confirm it only shows the \
             price.",
        ),
        def::<Chapter>("shot_ls", "List shots, all or one chapter's."),
        def::<ShotId>("shot_show", "Show a shot's file."),
        def::<ShotId>(
            "prompt",
            "The exact prompt and references a shot would send. Free.",
        ),
        def::<Target>("quote", "Price a shot or a whole chapter. Free."),
        paid::<Take>(
            "take",
            "Generate a take of a shot. SPENDS MONEY. Without confirm it only shows the price.",
        ),
        paid::<Run>(
            "run",
            "Run one operation outside any shot, e.g. an upscale. SPENDS MONEY. Without confirm \
             it only shows the price.",
        ),
        def::<ShotId>("takes", "List a shot's takes; * marks the selected one."),
        def::<Select>("select", "Pick the take a shot uses in the cut."),
        def::<Nothing>(
            "timeline",
            "The cut: shots in order with their selected takes, and the music tracks.",
        ),
        def::<Render>(
            "timeline_render",
            "Join the selected takes into one video with ffmpeg. Free.",
        ),
        def::<Cost>(
            "cost",
            "What the film has cost, and what's left of the budgets.",
        ),
        def::<Nothing>("cost_rates", "Every rate in use and where it comes from."),
        def::<Nothing>("cost_verify", "Check nobody edited the ledger."),
        def::<MaybePlugin>(
            "cost_reconcile",
            "Compare the ledger with what providers say they charged.",
        ),
        def::<Nothing>(
            "plugin_ls",
            "Installed plugins and their operations and models.",
        ),
        def::<PluginName>(
            "plugin_doctor",
            "Check a plugin talks the protocol properly. Free.",
        ),
        def::<MaybePlugin>(
            "plugin_balance",
            "What's left on each provider account. Free.",
        ),
        def::<PluginName>(
            "plugin_voices",
            "The voices a text to speech plugin can use: ids for element_voice. Free.",
        ),
    ]
}

fn parse<T: DeserializeOwned>(args: Value) -> Result<T, String> {
    let args = if args.is_null() {
        Value::Object(Default::default())
    } else {
        args
    };
    serde_json::from_value(args).map_err(|e| format!("bad arguments: {e}"))
}

/// What calling `name` with `args` does.
pub fn plan(name: &str, args: Value) -> Result<Plan, String> {
    Ok(match name {
        "init" => {
            let p: Init = parse(args)?;
            let mut args = a(["init", &p.dir]);
            opt(&mut args, "--name", p.name);
            opt(&mut args, "--aspect", p.aspect);
            Plan::Init { dir: p.dir, args }
        }
        "open_project" => Plan::Open {
            dir: parse::<Dir>(args)?.dir,
        },
        "story" | "style" => {
            let p: Doc = parse(args)?;
            let mut args = a([name]);
            opt(&mut args, "--set", p.text);
            Plan::run(args)
        }
        "format" => {
            let p: FormatArgs = parse(args)?;
            let mut args = a(["format"]);
            opt(&mut args, "--aspect", p.aspect);
            opt(&mut args, "--resolution", p.resolution);
            opt(&mut args, "--duration", p.duration);
            opt(&mut args, "--plugin", p.plugin);
            opt(&mut args, "--model", p.model);
            Plan::run(args)
        }
        "element_add" => {
            let p: ElementAdd = parse(args)?;
            let mut args = a(["element", "add", &p.kind, &p.name]);
            opt(&mut args, "--handle", p.handle);
            opt(&mut args, "--desc", p.description);
            Plan::run(args)
        }
        "element_anchor" => {
            let p: Anchor = parse(args)?;
            Plan::run(a(["element", "anchor", &p.handle, "--file", &p.file]))
        }
        "element_anchor_generate" => {
            let p: MakeAnchor = parse(args)?;
            let mut args = a(["element", "anchor", &p.handle, "--generate"]);
            opt(&mut args, "--prompt", p.prompt);
            opt(&mut args, "--plugin", p.plugin);
            opt(&mut args, "--model", p.model);
            for r in p.refs {
                args.extend(["--ref".into(), r]);
            }
            flag(&mut args, p.no_anchors, "--no-anchors");
            opt(&mut args, "--aspect", p.aspect);
            opt(&mut args, "--resolution", p.resolution);
            flag(&mut args, p.translate, "--translate");
            flag(&mut args, p.any_outfit, "--any-outfit");
            Plan::spend(args, p.confirm)
        }
        "shot_image" => {
            let p: ShotImage = parse(args)?;
            let mut args = a(["shot", "image", &p.shot]);
            opt(&mut args, "--note", p.note);
            if let Some(f) = p.file {
                args.extend(["--file".into(), f]);
            } else if let Some(n) = p.remove {
                args.extend(["--remove".into(), n.to_string()]);
            } else if let Some(n) = p.edit {
                args.extend(["--edit".into(), n.to_string()]);
            } else if p.generate {
                args.push("--generate".into());
                opt(&mut args, "--prompt", p.prompt);
                opt(&mut args, "--plugin", p.plugin);
                opt(&mut args, "--model", p.model);
                for r in p.refs {
                    args.extend(["--ref".into(), r]);
                }
                opt(&mut args, "--aspect", p.aspect);
                opt(&mut args, "--resolution", p.resolution);
                flag(&mut args, p.translate, "--translate");
                flag(&mut args, p.any_outfit, "--any-outfit");
                return Ok(Plan::spend(args, p.confirm));
            }
            Plan::run(args)
        }
        "frame" => {
            let p: Frame = parse(args)?;
            let mut args = a(["frame", &p.shot]);
            if p.clear {
                args.push("--clear".into());
                return Ok(Plan::run(args));
            }
            if let Some(f) = p.file {
                args.extend(["--file".into(), f]);
                return Ok(Plan::run(args));
            }
            opt(&mut args, "--plugin", p.plugin);
            opt(&mut args, "--model", p.model);
            for r in p.refs {
                args.extend(["--ref".into(), r]);
            }
            flag(&mut args, p.no_refs, "--no-refs");
            opt(&mut args, "--aspect", p.aspect);
            opt(&mut args, "--resolution", p.resolution);
            flag(&mut args, p.translate, "--translate");
            flag(&mut args, p.any_outfit, "--any-outfit");
            Plan::spend(args, p.confirm)
        }
        "element_voice" => {
            let p: Voice = parse(args)?;
            let mut args = a(["element", "voice", &p.handle, "--plugin", &p.plugin]);
            opt(&mut args, "--model", p.model);
            opt(&mut args, "--voice-id", p.voice_id);
            settings(&p.settings, "--set", &mut args);
            Plan::run(args)
        }
        "element_ls" => Plan::run(a(["element", "ls"])),
        "chapter_add" => Plan::run(a(["chapter", "add", &parse::<Title>(args)?.title])),
        "chapter_rename" => {
            let p: ChapterRename = parse(args)?;
            Plan::run(a(["chapter", "rename", &p.chapter, &p.title]))
        }
        "chapter_ls" => Plan::run(a(["chapter", "ls"])),
        "shot_add" => {
            let p: ShotAdd = parse(args)?;
            let mut args = a(["shot", "add", &p.chapter, "--prompt", &p.prompt]);
            opt(&mut args, "--after", p.after);
            opt(&mut args, "--title", p.title);
            opt(&mut args, "--plot", p.plot);
            opt(&mut args, "--duration", p.duration);
            opt(&mut args, "--transition", p.transition);
            opt(&mut args, "--plugin", p.plugin);
            opt(&mut args, "--model", p.model);
            opt(&mut args, "--recipe", p.recipe);
            Plan::run(args)
        }
        "shot_set" => {
            let p: ShotSet = parse(args)?;
            let mut args = a(["shot", "set", &p.shot]);
            opt(&mut args, "--title", p.title);
            opt(&mut args, "--plot", p.plot);
            opt(&mut args, "--prompt", p.prompt);
            opt(&mut args, "--frame-prompt", p.frame_prompt);
            opt(&mut args, "--duration", p.duration);
            opt(&mut args, "--transition", p.transition);
            opt(&mut args, "--continue-from", p.continue_from);
            opt(&mut args, "--recipe", p.recipe);
            opt(&mut args, "--model", p.model);
            opt(&mut args, "--plugin", p.plugin);
            opt(&mut args, "--resolution", p.resolution);
            for x in p.leave_out {
                args.extend(["--leave-out".into(), x]);
            }
            for x in p.put_back {
                args.extend(["--put-back".into(), x]);
            }
            Plan::run(args)
        }
        "shot_line" => {
            let p: Line = parse(args)?;
            let mut args = a(["shot", "line", &p.shot, &p.who, &p.text]);
            opt(&mut args, "--at", p.at);
            Plan::run(args)
        }
        "shot_say" => {
            let p: Say = parse(args)?;
            let mut args = a(["shot", "say", &p.shot, &p.line.to_string()]);
            if p.ls {
                args.push("--ls".into());
                return Ok(Plan::run(args));
            }
            if p.fresh {
                args.push("--fresh".into());
                return Ok(Plan::run(args));
            }
            if let Some(n) = p.pick {
                args.extend(["--use".into(), n.to_string()]);
                return Ok(Plan::run(args));
            }
            Plan::spend(args, p.confirm)
        }
        "shot_ls" => {
            let p: Chapter = parse(args)?;
            let mut args = a(["shot", "ls"]);
            args.extend(p.chapter);
            Plan::run(args)
        }
        "shot_show" => Plan::run(a(["shot", "show", &parse::<ShotId>(args)?.shot])),
        "prompt" => Plan::run(a(["prompt", &parse::<ShotId>(args)?.shot])),
        "quote" => Plan::run(a(["quote", &parse::<Target>(args)?.target])),
        "take" => {
            let p: Take = parse(args)?;
            let mut args = a(["take", &p.shot]);
            opt(&mut args, "--from-step", p.from_step);
            opt(&mut args, "--of", p.of);
            flag(&mut args, p.translate, "--translate");
            Plan::spend(args, p.confirm)
        }
        "run" => {
            let p: Run = parse(args)?;
            let mut args = a(["run", &p.op, "--plugin", &p.plugin, "--model", &p.model]);
            opt(&mut args, "--prompt", p.prompt);
            opt(&mut args, "--duration", p.duration);
            for (k, v) in &p.inputs {
                args.extend(["--input".into(), format!("{k}={v}")]);
            }
            for r in &p.refs {
                args.extend(["--ref".into(), r.clone()]);
            }
            settings(&p.params, "--param", &mut args);
            Plan::spend(args, p.confirm)
        }
        "takes" => Plan::run(a(["takes", &parse::<ShotId>(args)?.shot])),
        "select" => {
            let p: Select = parse(args)?;
            Plan::run(a(["select", &p.shot, &p.take]))
        }
        "timeline" => Plan::run(a(["timeline"])),
        "timeline_render" => {
            let p: Render = parse(args)?;
            let mut args = a(["timeline", "render"]);
            opt(&mut args, "--output", p.output);
            opt(&mut args, "--xfade", p.xfade);
            flag(&mut args, p.colormatch == Some(false), "--no-colormatch");
            Plan::run(args)
        }
        "cost" => {
            let p: Cost = parse(args)?;
            let mut args = a(["cost"]);
            opt(&mut args, "--by", p.by);
            Plan::run(args)
        }
        "cost_rates" => Plan::run(a(["cost", "rates"])),
        "cost_verify" => Plan::run(a(["cost", "verify"])),
        "cost_reconcile" => {
            let p: MaybePlugin = parse(args)?;
            let mut args = a(["cost", "reconcile"]);
            opt(&mut args, "--plugin", p.name);
            Plan::run(args)
        }
        "plugin_ls" => Plan::run(a(["plugin", "ls"])),
        "plugin_doctor" => Plan::run(a(["plugin", "doctor", &parse::<PluginName>(args)?.name])),
        "plugin_balance" => {
            let p: MaybePlugin = parse(args)?;
            let mut args = a(["plugin", "balance"]);
            args.extend(p.name);
            Plan::run(args)
        }
        "plugin_voices" => Plan::run(a(["plugin", "voices", &parse::<PluginName>(args)?.name])),
        _ => return Err(format!("no tool called {name}")),
    })
}
