//! `shotline agent`: the app's agent in the terminal. Its chat rounds are jobs like any other
//! spend; tools run this same binary in the film, and ones that spend only say their price.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result, bail};
use shotline_core::protocol::{Message, Op, Request, Tool};
use shotline_core::{Project, Task};
use shotline_tools::Plan;
use shotline_tools::agent::{Agent, Event, Hands};

use crate::shoot::{Go, job_cost, spend_once};

/// Runs the agent's chat on `plugin`'s `model` and the tools in `film`, with `exe` as shotline.
pub struct Cli {
    pub film: Project,
    pub plugin: String,
    pub model: String,
    pub exe: PathBuf,
}

impl Hands for Cli {
    fn chat(&self, messages: &[Message], tools: &[Tool]) -> Result<(Message, String), String> {
        self.round(messages, tools).map_err(|e| format!("{e:#}"))
    }

    fn run(&self, plan: &Plan) -> (bool, String) {
        let Plan::Run { args, spend } = plan else {
            return (false, "the film is open already".into());
        };
        match tool(&self.exe, &self.film.root, args, *spend) {
            Ok(r) => r,
            Err(e) => (false, format!("{e:#}")),
        }
    }
}

impl Cli {
    pub fn round(&self, messages: &[Message], tools: &[Tool]) -> Result<(Message, String)> {
        let req = Request {
            op: Op::TextChat,
            model: self.model.clone(),
            messages: messages.to_vec(),
            tools: tools.to_vec(),
            ..Request::default()
        };
        let job = spend_once(&self.film, &self.plugin, &req, None, "agent", None, Go::Yes)?
            .context("nothing was spent")?;
        let file = job
            .outputs
            .first()
            .with_context(|| format!("job {} sent back nothing", job.id))?;
        let text = std::fs::read_to_string(self.film.job_dir(job.id).join(file))?;
        let m: Message = serde_json::from_str(&text)
            .with_context(|| format!("job {}'s answer isn't a message", job.id))?;
        Ok((m, job_cost(&job)))
    }
}

/// Runs `shotline <args>` in `dir`. With `spend` Some(false) it's answered no at the prompt so it
/// only says the price; Some(true) spends.
pub fn tool(
    exe: &PathBuf,
    dir: &std::path::Path,
    args: &[String],
    spend: Option<bool>,
) -> Result<(bool, String)> {
    let mut args = args.to_vec();
    if spend == Some(true) {
        args.push("--yes".into());
    }
    let mut child = Command::new(exe)
        .args(&args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("running {}", exe.display()))?;
    let mut stdin = child.stdin.take().unwrap();
    if spend == Some(false) {
        let _ = stdin.write_all(b"n\n");
    }
    drop(stdin);
    let out = child.wait_with_output()?;
    let mut all = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() {
        all.push_str(&err);
    }
    Ok((out.status.success(), all.trim_end().to_string()))
}

/// The plugin and model the agent talks with: the ones given, or the film's assistant.
pub fn model(
    p: &Project,
    plugin: Option<String>,
    model: Option<String>,
) -> Result<(String, String)> {
    match (plugin, model) {
        (Some(pl), Some(m)) => Ok((pl, m)),
        (pl, m) => match p.config.model_for(Task::Assistant) {
            Some(r) => Ok((pl.unwrap_or(r.plugin), m.unwrap_or(r.model))),
            None => bail!(
                "no model for the agent: give --plugin and --model, or set [assistant] in \
                 shotline.toml"
            ),
        },
    }
}

pub fn ask(p: Project, plugin: String, model: String, text: &str) -> Result<()> {
    let hands = Cli {
        film: p,
        plugin,
        model,
        exe: std::env::current_exe()?,
    };
    let mut failed = None;
    Agent::new().ask(&hands, text, &AtomicBool::new(false), &mut |e| match e {
        Event::Cost(c) => println!("· round: {c}"),
        Event::Said(t) => println!("\n{t}\n"),
        Event::Doing { about, .. } => println!("→ {about}"),
        Event::Done { ok: false, out, .. } => println!("  failed: {out}"),
        Event::Done { .. } => {}
        Event::Price { about, price, plan } => {
            let Plan::Run { args, .. } = plan else { return };
            println!(
                "  waiting for you: {about}\n  {price}\n  to spend it: shotline {} --yes",
                args.join(" ")
            );
        }
        Event::Stopped(why) => failed = Some(why),
    });
    match failed {
        Some(why) => bail!(why),
        None => Ok(()),
    }
}
