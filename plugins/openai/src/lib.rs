//! Any chat API in OpenAI's shape: OpenAI itself, or OpenRouter, Groq, a local Ollama and others
//! through `OPENAI_BASE_URL`. Text goes to `POST /chat/completions` and is done right away.
//!
//! OpenAI doesn't say what its models cost, so prices come from `OPENAI_MODELS`, e.g.
//! `gpt-5.5-mini=0.25/2, gpt-5.5=1.25/10` in USD per million tokens in and out. Without it the
//! models are whatever `GET /models` lists; OpenRouter's list has prices in it, and a server on
//! this machine is free. A model with no price can't be quoted, so it can't be used.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use shotline_plugin::chat;
use shotline_plugin::protocol::{
    Description, ErrorKind, MediaKind, Message, ModelInfo, Op, Output, Outputs, PROTOCOL_VERSION,
    PluginError, Quote, Request, Role, State, Status,
};
use shotline_plugin::{Error, Plugin, Result};

pub const KEY_VAR: &str = "OPENAI_API_KEY";
pub const BASE_VAR: &str = "OPENAI_BASE_URL";
pub const MODELS_VAR: &str = "OPENAI_MODELS";
pub const BASE: &str = "https://api.openai.com/v1";

/// Room for an answer; the quote assumes all of it is used.
const MAX_TOKENS: u64 = 4096;

/// A model the plugin offers, and its price in USD per million tokens (in, out) if known.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub id: String,
    pub price: Option<(f64, f64)>,
    pub tools: bool,
    pub images: bool,
}

type Done = (Vec<u8>, Option<Quote>);

pub struct OpenAi {
    key: Option<String>,
    base: String,
    local: bool,
    /// From OPENAI_MODELS; None to ask the server.
    given: Option<Vec<Listed>>,
    listed: tokio::sync::Mutex<Option<Vec<Listed>>>,
    http: reqwest::Client,
    /// Finished jobs: what to write out, and what they cost.
    done: Mutex<HashMap<String, Done>>,
    next: Mutex<u64>,
}

pub fn from_env() -> OpenAi {
    let base = std::env::var(BASE_VAR)
        .ok()
        .filter(|b| !b.trim().is_empty())
        .unwrap_or_else(|| BASE.into());
    let given = std::env::var(MODELS_VAR).ok().map(|m| parse_models(&m));
    OpenAi::new(std::env::var(KEY_VAR).ok(), &base, given)
}

/// `id`, or `id=in/out` in USD per million tokens, separated by commas.
pub fn parse_models(text: &str) -> Vec<Listed> {
    text.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| {
            let (id, price) = match t.split_once('=') {
                Some((id, p)) => {
                    let price = p
                        .split_once('/')
                        .and_then(|(i, o)| Some((i.trim().parse().ok()?, o.trim().parse().ok()?)));
                    (id.trim(), price)
                }
                None => (t, None),
            };
            // Current models mostly see pictures; a local one is told otherwise in `new`.
            Listed {
                id: id.to_string(),
                price,
                tools: true,
                images: true,
            }
        })
        .collect()
}

/// A server on this machine costs nothing.
pub fn is_local(base: &str) -> bool {
    let host = base
        .split("://")
        .nth(1)
        .unwrap_or(base)
        .split(['/', ':'])
        .next()
        .unwrap_or("");
    matches!(host, "localhost" | "127.0.0.1" | "0.0.0.0" | "[")
}

/// The models in a `GET /models` answer, with OpenRouter's prices (USD a token) where it has them.
pub fn models_from_list(v: &Value) -> Vec<Listed> {
    v.get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m.get("id")?.as_str()?.to_string();
            let per = |k: &str| {
                let p = m.pointer(&format!("/pricing/{k}"))?;
                let n = match p {
                    Value::String(s) => s.parse::<f64>().ok()?,
                    v => v.as_f64()?,
                };
                Some(n * 1e6)
            };
            let price = per("prompt").zip(per("completion"));
            let tools = m
                .get("supported_parameters")
                .and_then(Value::as_array)
                .is_none_or(|p| p.iter().any(|x| x == "tools"));
            let images = m
                .pointer("/architecture/input_modalities")
                .and_then(Value::as_array)
                .is_some_and(|i| i.iter().any(|x| x == "image"));
            Some(Listed {
                id,
                price,
                tools,
                images,
            })
        })
        .collect()
}

fn other(msg: impl Into<String>) -> Error {
    PluginError::new(ErrorKind::Other, msg).into()
}

/// OpenAI's errors are `{"error": {"message", "type", "code"}}`; others are close enough.
pub fn map_error(status: u16, body: &Value) -> PluginError {
    let msg = body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .map(String::from)
        .unwrap_or_else(|| body.to_string());
    let text = body.to_string().to_lowercase();
    let kind = if text.contains("content_filter") || text.contains("content_policy") {
        ErrorKind::ContentPolicy
    } else {
        match status {
            401 | 403 => ErrorKind::Auth,
            402 | 429 => ErrorKind::Quota,
            404 => ErrorKind::NotFound,
            400 | 422 => ErrorKind::Validation,
            _ => ErrorKind::Other,
        }
    };
    PluginError::new(kind, msg)
}

impl OpenAi {
    pub fn new(key: Option<String>, base: &str, given: Option<Vec<Listed>>) -> OpenAi {
        // Most models people run at home only read text.
        let given = given.map(|mut l| {
            if is_local(base) {
                l.iter_mut().for_each(|m| m.images = false);
            }
            l
        });
        OpenAi {
            key,
            base: base.trim_end_matches('/').into(),
            local: is_local(base),
            given,
            listed: tokio::sync::Mutex::new(None),
            http: reqwest::Client::new(),
            done: Mutex::new(HashMap::new()),
            next: Mutex::new(0),
        }
    }

    /// Whether models with no price count as free.
    pub fn with_local(mut self, local: bool) -> OpenAi {
        self.local = local;
        self
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.key.as_deref().filter(|k| !k.is_empty()) {
            Some(k) => rb.bearer_auth(k),
            None => rb,
        }
    }

    /// What it offers: OPENAI_MODELS, or the server's list, asked once.
    async fn models(&self) -> Vec<Listed> {
        if let Some(g) = &self.given {
            return g.clone();
        }
        let mut cached = self.listed.lock().await;
        if let Some(l) = &*cached {
            return l.clone();
        }
        let got = self
            .auth(self.http.get(format!("{}/models", self.base)))
            .timeout(Duration::from_secs(5))
            .send()
            .await;
        let list = match got {
            Ok(r) if r.status().is_success() => r
                .json::<Value>()
                .await
                .map(|v| models_from_list(&v))
                .unwrap_or_default(),
            _ => return vec![],
        };
        *cached = Some(list.clone());
        list
    }

    async fn price(&self, model: &str) -> Result<(f64, f64)> {
        let m = self.models().await.into_iter().find(|m| m.id == model);
        if let Some(p) = m.and_then(|m| m.price) {
            return Ok(p);
        }
        if self.local {
            return Ok((0.0, 0.0));
        }
        let e = PluginError::new(
            ErrorKind::Validation,
            format!(
                "no price for {model}: set {MODELS_VAR}, e.g. {model}=0.25/2 for USD per million \
                 tokens in and out"
            ),
        );
        Err(e.field("model").into())
    }

    /// OpenAI's newer models only take `max_completion_tokens`; others know `max_tokens`.
    fn body(&self, req: &Request) -> Value {
        let mut r = req.clone();
        if req.op == Op::TextGenerate {
            r.messages = vec![Message::new(
                Role::User,
                req.prompt.clone().unwrap_or_default(),
            )];
            r.tools.clear();
        }
        let mut b = chat::body(&r);
        let key = if self.base.contains("api.openai.com") {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        b[key] = json!(MAX_TOKENS);
        for (k, v) in &req.params {
            b[k] = v.clone();
        }
        b
    }

    fn next_id(&self) -> u64 {
        let mut n = self.next.lock().unwrap();
        *n += 1;
        *n
    }
}

/// Text and chat jobs are done when `run` returns; their handles start with these.
const TEXT_JOB: &str = "text:";
const CHAT_JOB: &str = "chat:";

#[async_trait]
impl Plugin for OpenAi {
    async fn describe(&self) -> Result<Description> {
        let mut models = vec![];
        for m in self.models().await {
            let price = match (m.price, self.local) {
                (Some((i, o)), _) => format!("${i} in, ${o} out per million tokens"),
                (None, true) => "free, on this machine".to_string(),
                (None, false) => format!("no price yet: add it to {MODELS_VAR} to use it"),
            };
            models.push(ModelInfo {
                id: m.id.clone(),
                op: Op::TextChat,
                tools: m.tools,
                images: m.images,
                price: Some(price.clone()),
                ..ModelInfo::default()
            });
            models.push(ModelInfo {
                id: m.id,
                op: Op::TextGenerate,
                price: Some(price),
                ..ModelInfo::default()
            });
        }
        Ok(Description {
            name: "openai".into(),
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
        let rates = self.price(&req.model).await?;
        match req.op {
            Op::TextChat => Ok(chat::quote(req, rates, MAX_TOKENS)),
            Op::TextGenerate => {
                let chars = req.prompt.as_deref().unwrap_or("").chars().count() as f64;
                Ok(Quote {
                    amount: (chars * rates.0 + MAX_TOKENS as f64 * rates.1) / 1e6,
                    unit: "USD".into(),
                    units: None,
                    unit_name: None,
                })
            }
            _ => Err(Error::Unsupported(req.op.to_string())),
        }
    }

    async fn run(&self, req: &Request, _output_dir: &Path) -> Result<String> {
        if !matches!(req.op, Op::TextChat | Op::TextGenerate) {
            return Err(Error::Unsupported(req.op.to_string()));
        }
        let rates = self.price(&req.model).await?;
        let r = self
            .auth(self.http.post(format!("{}/chat/completions", self.base)))
            .json(&self.body(req))
            .timeout(Duration::from_secs(240))
            .send()
            .await
            .map_err(|e| other(format!("sending to {}: {e}", self.base)))?;
        let status = r.status().as_u16();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if status >= 300 {
            return Err(map_error(status, &v).into());
        }
        let message = chat::reply(&v).map_err(other)?;
        let cost = chat::cost(&v, rates);
        let (prefix, bytes) = if req.op == Op::TextChat {
            let b = serde_json::to_vec(&message).map_err(|e| other(e.to_string()))?;
            (CHAT_JOB, b)
        } else {
            if message.content.is_empty() {
                return Err(other(format!("no text in the answer: {v}")));
            }
            (TEXT_JOB, message.content.into_bytes())
        };
        let job = format!("{prefix}{}#{}", req.model, self.next_id());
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
        // Done before run returns; nothing left to stop.
        Ok(())
    }
}
