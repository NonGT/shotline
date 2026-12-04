//! Claude through Anthropic's Messages API (`POST /v1/messages`), for the built-in agent and for
//! drafts. Done when `run` returns.
//!
//! The API doesn't say what a model costs, so the current ones are listed here with their prices.
//! `ANTHROPIC_MODELS` replaces the list, e.g. `claude-sonnet-5-5, claude-x=3/15` in USD per million
//! tokens in and out; a known id needs no price.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use shotline_plugin::chat::{self, PICTURE_SIDE};
use shotline_plugin::protocol::{
    Description, ErrorKind, MediaKind, Message, ModelInfo, Op, Output, Outputs, PROTOCOL_VERSION,
    PluginError, Quote, Request, Role, State, Status, ToolCall,
};
use shotline_plugin::util::picture_url;
use shotline_plugin::{Error, Plugin, Result};

pub const KEY_VAR: &str = "ANTHROPIC_API_KEY";
pub const BASE_VAR: &str = "ANTHROPIC_BASE_URL";
pub const MODELS_VAR: &str = "ANTHROPIC_MODELS";
pub const BASE: &str = "https://api.anthropic.com";
const VERSION: &str = "2026-10-21";

/// Room for an answer, thinking included; the quote assumes all of it is used.
pub const MAX_TOKENS: u64 = 8192;

/// Current models and their USD per million tokens in and out.
pub const KNOWN: &[(&str, f64, f64)] = &[
    ("claude-sonnet-5-5", 2.0, 10.0),
    ("claude-haiku-5-5", 0.1, 0.5),
    ("claude-opus-5-5", 4.0, 20.0),
    ("claude-fable-5-2", 8.0, 40.0),
];

/// Cache writes cost a quarter more than input; reads at most a tenth of it.
const CACHE_WRITE: f64 = 1.25;
const CACHE_READ: f64 = 0.1;

#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub id: String,
    pub price: Option<(f64, f64)>,
}

type Done = (Vec<u8>, Option<Quote>);

pub struct Anthropic {
    key: Option<String>,
    base: String,
    models: Vec<Listed>,
    http: reqwest::Client,
    done: Mutex<HashMap<String, Done>>,
    next: Mutex<u64>,
}

pub fn from_env() -> Anthropic {
    let var = |k| {
        std::env::var(k)
            .ok()
            .filter(|v: &String| !v.trim().is_empty())
    };
    let base = var(BASE_VAR).unwrap_or_else(|| BASE.into());
    Anthropic::new(
        var(KEY_VAR),
        &base,
        var(MODELS_VAR).map(|m| parse_models(&m)),
    )
}

fn known(id: &str) -> Option<(f64, f64)> {
    KNOWN.iter().find(|k| k.0 == id).map(|k| (k.1, k.2))
}

/// `id`, or `id=in/out` in USD per million tokens, separated by commas.
pub fn parse_models(text: &str) -> Vec<Listed> {
    text.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| {
            let (id, price) = match t.split_once('=') {
                Some((id, p)) => (
                    id.trim(),
                    p.split_once('/')
                        .and_then(|(i, o)| Some((i.trim().parse().ok()?, o.trim().parse().ok()?))),
                ),
                None => (t, None),
            };
            Listed {
                id: id.into(),
                price: price.or_else(|| known(id)),
            }
        })
        .collect()
}

fn other(msg: impl Into<String>) -> Error {
    PluginError::new(ErrorKind::Other, msg).into()
}

/// Anthropic's errors are `{"type": "error", "error": {"type", "message"}}`.
pub fn map_error(status: u16, body: &Value) -> PluginError {
    let msg = body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .map(String::from)
        .unwrap_or_else(|| body.to_string());
    let kind = match body.pointer("/error/type").and_then(Value::as_str) {
        Some("authentication_error" | "permission_error") => ErrorKind::Auth,
        Some("rate_limit_error" | "billing_error") => ErrorKind::Quota,
        Some("not_found_error") => ErrorKind::NotFound,
        Some("invalid_request_error") => ErrorKind::Validation,
        _ => match status {
            401 | 403 => ErrorKind::Auth,
            402 | 429 => ErrorKind::Quota,
            404 => ErrorKind::NotFound,
            400 | 413 | 422 => ErrorKind::Validation,
            _ => ErrorKind::Other,
        },
    };
    PluginError::new(kind, msg)
}

/// A picture as an image block, or a line saying why it was left out.
fn picture(p: &Path) -> Value {
    let url = picture_url(p, "images", PICTURE_SIDE).map_err(|e| e.message);
    let parts = url.as_ref().map_err(String::clone).and_then(|u| {
        let (head, data) = u
            .strip_prefix("data:")
            .and_then(|r| r.split_once(";base64,"))
            .ok_or_else(|| format!("{} isn't a picture", p.display()))?;
        Ok((head.to_string(), data.to_string()))
    });
    match parts {
        Ok((media, data)) => json!({
            "type": "image",
            "source": {"type": "base64", "media_type": media, "data": data},
        }),
        Err(e) => json!({"type": "text", "text": format!("(picture left out: {e})")}),
    }
}

/// The Messages API body: system text on top, tool answers as `tool_result` blocks in a user
/// turn, and turns of the same side run together.
pub fn body(req: &Request) -> Value {
    let mut system = vec![];
    let mut turns: Vec<(&str, Vec<Value>)> = vec![];
    for m in &req.messages {
        let (role, blocks) = match m.role {
            Role::System => {
                system.push(m.content.as_str());
                continue;
            }
            Role::User => {
                let mut b: Vec<Value> = m.images.iter().map(|p| picture(p)).collect();
                if !m.content.trim().is_empty() || b.is_empty() {
                    b.push(json!({"type": "text", "text": m.content}));
                }
                ("user", b)
            }
            Role::Assistant => {
                let mut b = vec![];
                if !m.content.trim().is_empty() {
                    b.push(json!({"type": "text", "text": m.content}));
                }
                for c in &m.tool_calls {
                    let input = if c.arguments.is_object() {
                        c.arguments.clone()
                    } else {
                        json!({})
                    };
                    b.push(json!({"type": "tool_use", "id": c.id, "name": c.name, "input": input}));
                }
                if b.is_empty() {
                    continue;
                }
                ("assistant", b)
            }
            Role::Tool => (
                "user",
                vec![json!({
                    "type": "tool_result",
                    "tool_use_id": m.tool_call_id.clone().unwrap_or_default(),
                    "content": m.content,
                })],
            ),
        };
        match turns.last_mut() {
            Some((r, b)) if *r == role => {
                // Tool results come first in a user turn.
                if blocks.iter().any(|x| x["type"] == "tool_result") {
                    let at = b.iter().take_while(|x| x["type"] == "tool_result").count();
                    b.splice(at..at, blocks);
                } else {
                    b.extend(blocks);
                }
            }
            _ => turns.push((role, blocks)),
        }
    }
    let messages: Vec<Value> = turns
        .into_iter()
        .map(|(role, content)| json!({"role": role, "content": content}))
        .collect();
    let mut b = json!({
        "model": req.model,
        "max_tokens": MAX_TOKENS,
        "messages": messages,
        // The agent sends the same system prompt and tools every round.
        "cache_control": {"type": "ephemeral"},
    });
    if !system.is_empty() {
        b["system"] = json!(system.join("\n\n"));
    }
    if !req.tools.is_empty() {
        b["tools"] = req
            .tools
            .iter()
            .map(|t| {
                let mut schema = t.parameters.clone();
                if !schema.is_object() {
                    schema = json!({});
                }
                if schema.get("type").is_none() {
                    schema["type"] = json!("object");
                }
                json!({"name": t.name, "description": t.description, "input_schema": schema})
            })
            .collect();
    }
    for (k, v) in &req.params {
        b[k] = v.clone();
    }
    b
}

/// The answer as a message: its text, and its tool calls. Thinking isn't kept.
pub fn reply(v: &Value) -> std::result::Result<Message, PluginError> {
    if v.get("stop_reason").and_then(Value::as_str) == Some("refusal") {
        let why = v
            .pointer("/stop_details/explanation")
            .and_then(Value::as_str)
            .unwrap_or("the model declined this");
        return Err(PluginError::new(ErrorKind::ContentPolicy, why));
    }
    let blocks = v
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginError::new(ErrorKind::Other, format!("no content: {v}")))?;
    let mut text = vec![];
    let mut tool_calls = vec![];
    for b in blocks {
        match b.get("type").and_then(Value::as_str) {
            Some("text") => text.extend(b.get("text").and_then(Value::as_str)),
            Some("tool_use") => tool_calls.push(ToolCall {
                id: b["id"].as_str().unwrap_or("").into(),
                name: b["name"].as_str().unwrap_or("").into(),
                arguments: b.get("input").cloned().unwrap_or(json!({})),
            }),
            _ => {}
        }
    }
    Ok(Message {
        tool_calls,
        ..Message::new(Role::Assistant, text.join("\n\n").trim())
    })
}

/// What an answer cost, from its `usage`.
pub fn cost(v: &Value, (input, output): (f64, f64)) -> Option<Quote> {
    let used = |k: &str| v.pointer(&format!("/usage/{k}")).and_then(Value::as_f64);
    let (i, o) = (used("input_tokens")?, used("output_tokens")?);
    let w = used("cache_creation_input_tokens").unwrap_or(0.0);
    let r = used("cache_read_input_tokens").unwrap_or(0.0);
    Some(Quote {
        amount: ((i + w * CACHE_WRITE + r * CACHE_READ) * input + o * output) / 1e6,
        unit: "USD".into(),
        units: Some(i + w + r + o),
        unit_name: Some("tokens".into()),
    })
}

impl Anthropic {
    pub fn new(key: Option<String>, base: &str, given: Option<Vec<Listed>>) -> Anthropic {
        let models = given.unwrap_or_else(|| {
            KNOWN
                .iter()
                .map(|k| Listed {
                    id: k.0.into(),
                    price: Some((k.1, k.2)),
                })
                .collect()
        });
        Anthropic {
            key,
            base: base.trim_end_matches('/').into(),
            models,
            http: reqwest::Client::new(),
            done: Mutex::new(HashMap::new()),
            next: Mutex::new(0),
        }
    }

    fn price(&self, model: &str) -> Result<(f64, f64)> {
        if let Some(p) = self
            .models
            .iter()
            .find(|m| m.id == model)
            .and_then(|m| m.price)
        {
            return Ok(p);
        }
        let e = PluginError::new(
            ErrorKind::Validation,
            format!(
                "no price for {model}: add it to {MODELS_VAR}, e.g. {model}=3/15 for USD per \
                 million tokens in and out"
            ),
        );
        Err(e.field("model").into())
    }

    fn request(&self, req: &Request) -> Request {
        let mut r = req.clone();
        if req.op == Op::TextGenerate {
            r.messages = vec![Message::new(
                Role::User,
                req.prompt.clone().unwrap_or_default(),
            )];
            r.tools.clear();
        }
        r
    }
}

const TEXT_JOB: &str = "text:";
const CHAT_JOB: &str = "chat:";

#[async_trait]
impl Plugin for Anthropic {
    async fn describe(&self) -> Result<Description> {
        let mut models = vec![];
        for m in &self.models {
            let price = match m.price {
                Some((i, o)) => format!("${i} in, ${o} out per million tokens"),
                None => format!("no price yet: add it to {MODELS_VAR} to use it"),
            };
            models.push(ModelInfo {
                id: m.id.clone(),
                op: Op::TextChat,
                tools: true,
                images: true,
                price: Some(price.clone()),
                ..ModelInfo::default()
            });
            models.push(ModelInfo {
                id: m.id.clone(),
                op: Op::TextGenerate,
                price: Some(price),
                ..ModelInfo::default()
            });
        }
        Ok(Description {
            name: "anthropic".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            protocol: PROTOCOL_VERSION,
            env: vec![KEY_VAR.into()],
            optional_env: vec![BASE_VAR.into(), MODELS_VAR.into()],
            models,
            editor: false,
            app: String::new(),
        })
    }

    async fn quote(&self, req: &Request) -> Result<Quote> {
        if !matches!(req.op, Op::TextChat | Op::TextGenerate) {
            return Err(Error::Unsupported(req.op.to_string()));
        }
        let rates = self.price(&req.model)?;
        Ok(chat::quote(&self.request(req), rates, MAX_TOKENS))
    }

    async fn run(&self, req: &Request, _output_dir: &Path) -> Result<String> {
        if !matches!(req.op, Op::TextChat | Op::TextGenerate) {
            return Err(Error::Unsupported(req.op.to_string()));
        }
        let rates = self.price(&req.model)?;
        let mut rb = self
            .http
            .post(format!("{}/v1/messages", self.base))
            .header("anthropic-version", VERSION)
            .json(&body(&self.request(req)))
            .timeout(Duration::from_secs(300));
        if let Some(k) = &self.key {
            rb = rb.header("x-api-key", k);
        }
        let r = rb
            .send()
            .await
            .map_err(|e| other(format!("sending to {}: {e}", self.base)))?;
        let status = r.status().as_u16();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if status >= 300 {
            return Err(map_error(status, &v).into());
        }
        let message = reply(&v)?;
        let cost = cost(&v, rates);
        let (prefix, bytes) = if req.op == Op::TextChat {
            let b = serde_json::to_vec(&message).map_err(|e| other(e.to_string()))?;
            (CHAT_JOB, b)
        } else {
            if message.content.is_empty() {
                return Err(other(format!("no text in the answer: {v}")));
            }
            (TEXT_JOB, message.content.into_bytes())
        };
        let n = {
            let mut n = self.next.lock().unwrap();
            *n += 1;
            *n
        };
        let job = format!("{prefix}{}#{n}", req.model);
        self.done.lock().unwrap().insert(job.clone(), (bytes, cost));
        Ok(job)
    }

    async fn poll(&self, job: &str) -> Result<Status> {
        match self.done.lock().unwrap().get(job) {
            Some((_, cost)) => Ok(Status {
                state: State::Done,
                progress: Some(1.0),
                error: None,
                cost: cost.clone(),
            }),
            None => Err(PluginError::new(ErrorKind::NotFound, format!("{job} is gone")).into()),
        }
    }

    async fn fetch(&self, job: &str, output_dir: &Path) -> Result<Outputs> {
        let (bytes, _) = self.done.lock().unwrap().remove(job).ok_or_else(|| {
            Error::from(PluginError::new(
                ErrorKind::NotFound,
                format!("{job} isn't done"),
            ))
        })?;
        let chat = job.starts_with(CHAT_JOB);
        let file = if chat { "reply.json" } else { "out.txt" };
        let data = chat.then(|| serde_json::from_slice(&bytes).ok()).flatten();
        let io = |e: std::io::Error| other(e.to_string());
        std::fs::create_dir_all(output_dir).map_err(io)?;
        std::fs::write(output_dir.join(file), bytes).map_err(io)?;
        Ok(Outputs {
            outputs: vec![Output {
                file: file.into(),
                kind: MediaKind::Data,
            }],
            data,
        })
    }

    async fn cancel(&self, _job: &str) -> Result<()> {
        Ok(())
    }
}
