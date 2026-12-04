//! The agent in the app: a chat model with the co-director's tools, run a round at a time.
//! Its own rounds are paid without asking (they're cents); a tool that spends only ever gets a
//! price here, and the person decides on it in the app.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;
use shotline_protocol::{Message, Role, Tool, ToolCall};

use crate::{CO_DIRECTOR, Plan, plan, tools};

/// Added to CO_DIRECTOR.md for the agent in the app.
pub const IN_APP: &str = "\n\n## In the app\n\nYou're inside the shotline app, with the film \
    open. Tools that spend money never spend from your calls: they come back with the price, \
    and the app shows the user that price with a button to go ahead. Don't ask them to confirm \
    in words and don't call it again; say what's waiting and carry on with what's free. Answer \
    in the language the user writes in.\n";

/// Rounds in one go before it stops and asks to carry on.
pub const MOST_ROUNDS: usize = 24;
/// Asks the model is sent each round, with all that came of them; older ones stay in the
/// conversation but aren't paid for again.
pub const KEEP_ASKS: usize = 10;

/// What the agent does with the world: its chat rounds and the tools.
pub trait Hands {
    /// One round: the model's next message, and what it cost, said in a line.
    fn chat(&self, messages: &[Message], tools: &[Tool]) -> Result<(Message, String), String>;
    /// Runs a tool call. Returns whether it worked, and what it printed.
    fn run(&self, plan: &Plan) -> (bool, String);
}

/// What happened, for showing as it goes.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A round was paid for.
    Cost(String),
    /// The model said something to the person.
    Said(String),
    /// It's calling a tool: in plain words, and the call.
    Doing { about: String, call: ToolCall },
    /// What the tool said, and whether it worked.
    Done { call: String, ok: bool, out: String },
    /// A tool that spends, priced: `plan` spends it once the person agrees.
    Price {
        about: String,
        price: String,
        plan: Plan,
    },
    /// It stopped before finishing.
    Stopped(String),
}

/// One conversation with the agent.
pub struct Agent {
    pub messages: Vec<Message>,
}

impl Default for Agent {
    fn default() -> Self {
        Agent::new()
    }
}

impl Agent {
    pub fn new() -> Agent {
        Agent {
            messages: vec![Message::new(Role::System, format!("{CO_DIRECTOR}{IN_APP}"))],
        }
    }

    /// Carries on a conversation kept from before, with today's system prompt.
    pub fn resume(messages: Vec<Message>) -> Agent {
        let mut a = Agent::new();
        a.messages
            .extend(messages.into_iter().filter(|m| m.role != Role::System));
        a
    }

    /// Everything but the system prompt, for keeping.
    pub fn kept(&self) -> &[Message] {
        let start = usize::from(
            self.messages
                .first()
                .is_some_and(|m| m.role == Role::System),
        );
        &self.messages[start..]
    }

    /// What a round sends: the system prompt and the last KEEP_ASKS asks, starting at an ask so
    /// no tool answer comes without its call.
    pub fn window(&self) -> Vec<Message> {
        let asks: Vec<usize> = self
            .messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role == Role::User)
            .map(|(i, _)| i)
            .collect();
        let Some(&from) = asks.iter().rev().nth(KEEP_ASKS - 1) else {
            return self.messages.clone();
        };
        let mut out: Vec<Message> = self
            .messages
            .iter()
            .take_while(|m| m.role == Role::System)
            .cloned()
            .collect();
        out.extend_from_slice(&self.messages[from..]);
        out
    }

    /// The tools as the model sees them: no film opening (the app has one open) and no
    /// `confirm`, since it can't spend.
    pub fn tools() -> Vec<Tool> {
        tools()
            .into_iter()
            .filter(|t| !matches!(t.name, "init" | "open_project"))
            .map(|t| {
                let mut schema = t.schema;
                if let Some(Value::Object(p)) = schema.get_mut("properties") {
                    p.remove("confirm");
                }
                if let Some(Value::Array(r)) = schema.get_mut("required") {
                    r.retain(|x| x != "confirm");
                }
                Tool {
                    name: t.name.into(),
                    description: t
                        .about
                        .replace(" Without confirm it only shows the price.", "")
                        .replace("; without confirm it only shows the price", ""),
                    parameters: Value::Object(schema),
                }
            })
            .collect()
    }

    /// Asks `text` and works until the model answers without calling anything, `stop` is set,
    /// or MOST_ROUNDS go by.
    pub fn ask(
        &mut self,
        hands: &dyn Hands,
        text: &str,
        stop: &AtomicBool,
        on: &mut dyn FnMut(Event),
    ) {
        self.ask_with(hands, Message::new(Role::User, text), stop, on);
    }

    /// Like `ask`, with a whole message, e.g. one with pictures.
    pub fn ask_with(
        &mut self,
        hands: &dyn Hands,
        ask: Message,
        stop: &AtomicBool,
        on: &mut dyn FnMut(Event),
    ) {
        self.messages.push(ask);
        let tools = Agent::tools();
        for _ in 0..MOST_ROUNDS {
            if stop.load(Ordering::Relaxed) {
                on(Event::Stopped("stopped".into()));
                return;
            }
            let (reply, cost) = match hands.chat(&self.window(), &tools) {
                Ok(r) => r,
                Err(e) => {
                    on(Event::Stopped(e));
                    return;
                }
            };
            on(Event::Cost(cost));
            if !reply.content.trim().is_empty() {
                on(Event::Said(reply.content.trim().to_string()));
            }
            let calls = reply.tool_calls.clone();
            self.messages.push(reply);
            if calls.is_empty() {
                return;
            }
            for call in calls {
                // Every call gets an answer, or the next round is refused.
                if stop.load(Ordering::Relaxed) {
                    self.messages
                        .push(Message::tool(&call.id, "Not run: the user stopped you."));
                    continue;
                }
                let answer = self.call(hands, &call, on);
                self.messages.push(Message::tool(&call.id, answer));
            }
        }
        on(Event::Stopped(format!(
            "stopped after {MOST_ROUNDS} rounds; ask it to carry on"
        )));
    }

    fn call(&self, hands: &dyn Hands, call: &ToolCall, on: &mut dyn FnMut(Event)) -> String {
        let about = describe(&call.name, &call.arguments);
        on(Event::Doing {
            about: about.clone(),
            call: call.clone(),
        });
        let mut args = call.arguments.clone();
        if let Value::Object(m) = &mut args {
            m.remove("confirm");
        }
        let p = match plan(&call.name, args) {
            Ok(Plan::Init { .. } | Plan::Open { .. }) => {
                Err("the app has the film open already".to_string())
            }
            r => r,
        };
        let p = match p {
            Ok(p) => p,
            Err(e) => {
                on(Event::Done {
                    call: call.id.clone(),
                    ok: false,
                    out: e.clone(),
                });
                return e;
            }
        };
        let (ok, out) = hands.run(&p);
        on(Event::Done {
            call: call.id.clone(),
            ok,
            out: out.clone(),
        });
        match p {
            Plan::Run {
                args,
                spend: Some(_),
            } if ok => {
                on(Event::Price {
                    about,
                    price: out.clone(),
                    plan: Plan::Run {
                        args,
                        spend: Some(true),
                    },
                });
                format!(
                    "{out}\nNothing was spent. The app shows the user this price with a button; \
                     it's theirs to decide."
                )
            }
            _ => out,
        }
    }
}

/// A tool call in plain words, for the panel.
pub fn describe(name: &str, args: &Value) -> String {
    let s = |k: &str| {
        args.get(k)
            .map(|v| match v {
                Value::String(t) => t.clone(),
                v => v.to_string(),
            })
            .unwrap_or_default()
    };
    let has = |k: &str| args.get(k).is_some_and(|v| !v.is_null());
    match name {
        "story" | "style" if has("text") => format!("Writing the {name}"),
        "story" | "style" => format!("Reading the {name}"),
        "format" => "Looking at the format".into(),
        "element_add" => format!("Adding {} {}", s("kind"), s("name")),
        "element_anchor" => format!("Adding an anchor to @{}", s("handle")),
        "element_anchor_generate" => format!("Pricing a new anchor for @{}", s("handle")),
        "element_voice" => format!("Giving @{} a voice", s("handle")),
        "element_ls" => "Looking at the elements".into(),
        "chapter_add" => format!("Adding chapter \"{}\"", s("title")),
        "chapter_rename" => format!("Renaming chapter {}", s("chapter")),
        "chapter_ls" => "Looking at the chapters".into(),
        "shot_add" => format!("Adding a shot to chapter {}", s("chapter")),
        "shot_set" => format!("Changing {}", s("shot")),
        "shot_line" => format!("Giving {} a line for {}", s("shot"), s("who")),
        "shot_say" => format!("Line {} of {}", s("line"), s("shot")),
        "shot_image" if has("generate") => format!("Pricing a picture for {}", s("shot")),
        "shot_image" => format!("{}'s pictures", s("shot")),
        "frame" => format!("Storyboard frame for {}", s("shot")),
        "shot_ls" if has("chapter") => format!("Looking at chapter {}'s shots", s("chapter")),
        "shot_ls" => "Looking at the shots".into(),
        "shot_show" => format!("Reading {}", s("shot")),
        "prompt" => format!("Reading {}'s prompt", s("shot")),
        "quote" => format!("Pricing {}", s("target")),
        "take" => format!("Pricing a take of {}", s("shot")),
        "run" => format!("Pricing {}", s("op")),
        "takes" => format!("Looking at {}'s takes", s("shot")),
        "select" => format!("Picking take {} for {}", s("take"), s("shot")),
        "timeline" => "Looking at the cut".into(),
        "timeline_render" => "Rendering the cut".into(),
        "cost" | "cost_rates" | "cost_verify" | "cost_reconcile" => "Looking at the costs".into(),
        "plugin_ls" | "plugin_doctor" => "Looking at the plugins".into(),
        "plugin_balance" => "Checking balances".into(),
        "plugin_voices" => format!("Listing {}'s voices", s("name")),
        _ => name.replace('_', " "),
    }
}
