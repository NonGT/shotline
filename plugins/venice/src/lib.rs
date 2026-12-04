//! Venice video generation.
//!
//! `POST /video/quote` is free, `POST /video/queue` starts a job, `POST /video/retrieve` answers
//! with JSON while it runs and with the video itself once it's done. Durations are whole seconds
//! written as `"8s"`. Venice won't take a start frame (`image_url`) or end frame together with
//! reference images. Errors look like `{"error": "...", "details": {"field": {"_errors": [...]}}}`.
//! `GET /api_keys/rate_limits` has the account's balances: USD, DIEM and bundled credits.
//!
//! Images are made right away: `POST /image/generate` answers with base64 images, and requests
//! with references go to `POST /image/multi-edit` with the model's `-edit` twin, which answers
//! with the image itself. Prices come from the model lists (`GET /models?type=image` and
//! `?type=inpaint` for the edit twins).
//!
//! Text goes to `POST /chat/completions` (OpenAI style) and is done right away too. Prices are
//! USD per million tokens in and out, from `GET /models?type=text`; the answer's `usage` says
//! how many were used.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Map, Value, json};
use shotline_plugin::protocol::{
    Amount, Balance, Description, ErrorKind, MediaKind, Message, ModelInfo, Op, Output, Outputs,
    PROTOCOL_VERSION, PluginError, Quote, Request, Role, SpokenLine, State, Status, ToolCall,
};
use shotline_plugin::util::{data_url, delivery, picture_url};
use shotline_plugin::{Error, Plugin, Result};

pub const KEY_VAR: &str = "VENICE_API_KEY";
const BASE: &str = "https://api.venice.ai/api/v1";
/// Goes at a request, the first and three more when the connection drops.
const TRIES: u64 = 4;

const WIDE: &[&str] = &["1:1", "3:2", "16:9", "21:9", "9:16", "2:3", "3:4", "4:5"];

/// Image models that have an `-edit` twin, so they can take references. (id, max references,
/// resolutions, aspect ratios both the model and its twin take)
const IMAGES: &[(&str, usize, &[&str], &[&str])] = &[
    ("nano-banana-2", 6, &["1K", "2K", "4K"], WIDE),
    ("nano-banana-pro", 6, &["1K", "2K", "4K"], WIDE),
    (
        "seedream-v5-pro",
        6,
        &["1K", "2K"],
        &["1:1", "3:2", "16:9", "9:16", "2:3", "3:4", "4:3"],
    ),
    (
        "seedream-v5-lite",
        6,
        &[],
        &["1:1", "3:2", "16:9", "9:16", "2:3", "3:4", "4:5", "4:3"],
    ),
    (
        "seedream-v4",
        6,
        &[],
        &["1:1", "3:2", "16:9", "9:16", "2:3", "3:4", "4:5"],
    ),
    ("qwen-image-2-1-pro", 10, &["1K", "2K"], WIDE),
    ("gpt-image-2", 6, &["1K", "2K", "4K"], WIDE),
];

/// Text models for drafting prompts. Venice has many more; add one here to use it.
const TEXTS: &[&str] = &[
    "claude-haiku-5-5",
    "claude-sonnet-5-5",
    "gemini-3-6-flash",
    "deepseek-v4-flash",
    "qwen3-235b-a22b-instruct-2507",
];

/// Chat models for the agent, all able to call tools. Venice has more; any of them with
/// `supportsFunctionCalling` works when picked by id.
const CHATS: &[&str] = &[
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
    "gemini-3-6-flash",
    "deepseek-v4-flash",
    "qwen3-235b-a22b-instruct-2507",
    "venice-uncensored-1-2",
];

/// Room for the answer. Drafts are a paragraph; the quote assumes all of it gets used.
const MAX_TOKENS: u64 = 2048;
/// Room for one chat round's answer, tool calls included.
const CHAT_MAX_TOKENS: u64 = 4096;

pub fn models() -> Vec<ModelInfo> {
    let mut models = vec![ModelInfo {
        id: "minimax-h3-max-reference-to-video".into(),
        op: Op::VideoGenerate,
        ref_image: Some("<Picture {n}>".into()),
        max_images: Some(30),
        max_audio: Some(1),
        min_duration: Some(5.0),
        max_duration: Some(15.0),
        whole_seconds: true,
        resolutions: vec!["480P".into(), "768P".into(), "1080P".into()],
        aspects: ["adaptive", "21:9", "16:9", "4:3", "1:1", "3:4", "9:16"]
            .map(String::from)
            .to_vec(),
        start_frame: true,
        start_frame_with_refs: false,
        audio_input: true,
        audio_needs_image: true,
        audio_mix: true,
        frame_as_reference: true,
        price: Some("by length and resolution, e.g. about $0.48 for 8 s at 480P".into()),
        params_schema: Some(json!({
            "type": "object",
            "properties": {
                "negative_prompt": {
                    "type": "string", "title": "Leave out",
                    "description": "what shouldn't be in the video"
                }
            }
        })),
        ..ModelInfo::default()
    }];
    // No references or audio, but it ends on a frame, so it can bridge two clips.
    models.push(ModelInfo {
        id: "minimax-h3-max-image-to-video".into(),
        op: Op::VideoGenerate,
        min_duration: Some(5.0),
        max_duration: Some(15.0),
        whole_seconds: true,
        resolutions: vec!["480P".into(), "768P".into(), "1080P".into()],
        start_frame: true,
        end_frame: true,
        price: Some("by length and resolution, e.g. about $0.21 for 5 s at 480P".into()),
        ..ModelInfo::default()
    });
    for id in TEXTS {
        models.push(ModelInfo {
            id: id.to_string(),
            op: Op::TextGenerate,
            price: Some("per token read and written; cents for a draft or a translation".into()),
            ..ModelInfo::default()
        });
    }
    for id in CHATS {
        models.push(ModelInfo {
            id: id.to_string(),
            op: Op::TextChat,
            tools: true,
            price: Some(
                "per token read and written; each round sends the whole talk so far".into(),
            ),
            ..ModelInfo::default()
        });
    }
    for (id, max, resolutions, aspects) in IMAGES {
        models.push(ModelInfo {
            id: id.to_string(),
            op: Op::ImageGenerate,
            ref_image: Some("image {n}".into()),
            max_images: Some(*max),
            resolutions: resolutions.iter().map(|r| r.to_string()).collect(),
            aspects: aspects.iter().map(|a| a.to_string()).collect(),
            params_schema: Some(image_options()),
            price: Some(image_price_note(id).into()),
            ..ModelInfo::default()
        });
    }
    models
}

/// How an image model is charged, for picking one. Venice's list has the exact prices.
fn image_price_note(id: &str) -> &'static str {
    match id {
        "seedream-v4" => "about $0.05 an image",
        "seedream-v5-pro" => {
            "about $0.06 at 1K, $0.11 at 2K; each reference past the first adds a little"
        }
        _ => "per image, more at a higher resolution; references past the first can add to it",
    }
}

/// Options that don't change the price; enhance_prompt and quality would.
fn image_options() -> Value {
    json!({
        "type": "object",
        "properties": {
            "safe_mode": {
                "type": "boolean", "default": true, "title": "Safe mode",
                "description": "blurs images Venice takes for adult content",
                "x-safety": true
            },
            "hide_watermark": {
                "type": "boolean", "default": false, "title": "Hide watermark",
                "description": "for images made without references; Venice may still add it"
            }
        }
    })
}

pub struct Venice {
    key: Option<String>,
    base: String,
    http: reqwest::Client,
    /// Finished videos and images, kept from `poll` (or `run`) until `fetch`.
    done: Mutex<HashMap<String, Done>>,
    refs: Mutex<HashMap<String, Vec<usize>>>,
    /// Model lists for image prices: (`type=image`, `type=inpaint`).
    prices: tokio::sync::Mutex<Option<(Value, Value)>>,
    text_prices: tokio::sync::Mutex<Option<Value>>,
    next: Mutex<u64>,
}

enum Done {
    Bytes(Vec<u8>),
    Url(String),
    Text(String, Option<Quote>),
}

struct Resp {
    status: u16,
    content_type: String,
    body: Vec<u8>,
    violation: bool,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&self.body).into_owned()))
    }
}

pub fn from_env() -> Venice {
    Venice::new(std::env::var(KEY_VAR).ok(), BASE)
}

fn other(msg: impl Into<String>) -> Error {
    PluginError::new(ErrorKind::Other, msg).into()
}

impl Venice {
    pub fn new(key: Option<String>, base: &str) -> Venice {
        Venice {
            key,
            base: base.trim_end_matches('/').into(),
            http: reqwest::Client::new(),
            done: Mutex::new(HashMap::new()),
            refs: Mutex::new(HashMap::new()),
            prices: tokio::sync::Mutex::new(None),
            text_prices: tokio::sync::Mutex::new(None),
            next: Mutex::new(0),
        }
    }

    async fn post(&self, path: &str, body: &Value) -> Result<Resp> {
        self.send(self.http.post(format!("{}{path}", self.base)).json(body))
            .await
    }

    async fn send(&self, rb: reqwest::RequestBuilder) -> Result<Resp> {
        let key = self.key.as_deref().ok_or_else(|| {
            Error::from(PluginError::new(
                ErrorKind::Auth,
                format!("{KEY_VAR} isn't set"),
            ))
        })?;
        let mut rb = rb.bearer_auth(key);
        // Venice sometimes drops the connection mid-upload (TLS BadRecordMac) and the same
        // request goes through a moment later. Never after a timeout: that one may have landed.
        let mut tries = 0;
        let r = loop {
            tries += 1;
            let again = rb.try_clone();
            match rb.send().await {
                Ok(r) => break r,
                Err(e) if tries < TRIES && !e.is_timeout() && again.is_some() => {
                    tokio::time::sleep(Duration::from_millis(1000 * tries)).await;
                    rb = again.unwrap();
                }
                Err(e) => {
                    return Err(other(format!(
                        "can't reach Venice: {}",
                        shotline_plugin::util::why(&e)
                    )));
                }
            }
        };
        let status = r.status().as_u16();
        let header = |k: &str| {
            r.headers()
                .get(k)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string()
        };
        let content_type = header("content-type");
        let violation = header("x-venice-is-content-violation") == "true";
        let body = r
            .bytes()
            .await
            .map_err(|e| other(format!("Venice dropped the connection: {e}")))?
            .to_vec();
        Ok(Resp {
            status,
            content_type,
            body,
            violation,
        })
    }

    async fn model_list(&self, kind: &str) -> Result<Value> {
        let r = self
            .send(self.http.get(format!("{}/models?type={kind}", self.base)))
            .await?;
        let v = r.json();
        if r.status >= 300 {
            return Err(map_error(r.status, &v, &[]).into());
        }
        Ok(v)
    }

    async fn image_price(&self, req: &Request) -> Result<f64> {
        let mut cached = self.prices.lock().await;
        if cached.is_none() {
            *cached = Some((
                self.model_list("image").await?,
                self.model_list("inpaint").await?,
            ));
        }
        let (images, edits) = cached.as_ref().unwrap();
        let edit = !req.references.is_empty();
        let (list, id) = if edit {
            (edits, format!("{}-edit", req.model))
        } else {
            (images, req.model.clone())
        };
        image_price(list, &id, req.resolution.as_deref(), req.references.len()).ok_or_else(|| {
            PluginError::new(
                ErrorKind::Validation,
                format!("Venice's model list has no price for {id}"),
            )
            .field("model")
            .into()
        })
    }

    /// USD per million tokens (in, out) for a text model.
    async fn text_rates(&self, model: &str) -> Result<(f64, f64)> {
        let mut cached = self.text_prices.lock().await;
        if cached.is_none() {
            *cached = Some(self.model_list("text").await?);
        }
        text_rates(cached.as_ref().unwrap(), model).ok_or_else(|| {
            PluginError::new(
                ErrorKind::Validation,
                format!("Venice's model list has no price for {model}"),
            )
            .field("model")
            .into()
        })
    }

    async fn text(&self, req: &Request) -> Result<String> {
        let r = self.post("/chat/completions", &text_body(req)).await?;
        let v = r.json();
        if r.status >= 300 {
            return Err(map_error(r.status, &v, &[]).into());
        }
        let text = v
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .map(strip_thinking)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| other(format!("Venice sent no text: {v}")))?;
        let cost = match self.text_rates(&req.model).await {
            Ok(rates) => text_cost(&v, rates),
            Err(_) => None,
        };
        let job = format!("{TEXT_JOB}{}#{}", req.model, self.next_id());
        self.done
            .lock()
            .unwrap()
            .insert(job.clone(), Done::Text(text, cost));
        Ok(job)
    }

    async fn chat(&self, req: &Request) -> Result<String> {
        let r = self.post("/chat/completions", &chat_body(req)).await?;
        let v = r.json();
        if r.status >= 300 {
            return Err(map_error(r.status, &v, &[]).into());
        }
        let message = chat_reply(&v)?;
        let cost = match self.text_rates(&req.model).await {
            Ok(rates) => text_cost(&v, rates),
            Err(_) => None,
        };
        let job = format!("{CHAT_JOB}{}#{}", req.model, self.next_id());
        let json = serde_json::to_string(&message).map_err(|e| other(e.to_string()))?;
        self.done
            .lock()
            .unwrap()
            .insert(job.clone(), Done::Text(json, cost));
        Ok(job)
    }

    fn next_id(&self) -> u64 {
        let mut next = self.next.lock().unwrap();
        *next += 1;
        *next
    }

    async fn image(&self, req: &Request) -> Result<String> {
        let (path, b, refs) = image_body(req)?;
        let r = self.post(path, &b).await?;
        if r.status >= 300 {
            return Err(map_error(r.status, &r.json(), &refs).into());
        }
        if r.violation {
            return Err(PluginError::new(
                ErrorKind::ContentPolicy,
                "Venice flagged the image as against its terms",
            )
            .into());
        }
        let bytes = if r.content_type.starts_with("image/") {
            r.body
        } else {
            let v = r.json();
            let b64 = v
                .pointer("/images/0")
                .and_then(Value::as_str)
                .ok_or_else(|| other(format!("Venice sent no image: {v}")))?;
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| other(format!("Venice's image isn't base64: {e}")))?
        };
        let job = format!("{IMAGE_JOB}{}#{}", req.model, self.next_id());
        self.done
            .lock()
            .unwrap()
            .insert(job.clone(), Done::Bytes(bytes));
        Ok(job)
    }
}

/// Image and text jobs are done by the time `run` returns; their handles start with these.
const IMAGE_JOB: &str = "image:";
const TEXT_JOB: &str = "text:";
const CHAT_JOB: &str = "chat:";

/// A text.chat request in OpenAI's shape, which Venice takes.
pub fn chat_body(req: &Request) -> Value {
    let messages: Vec<Value> = req
        .messages
        .iter()
        .map(|m| {
            let role = match m.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            };
            let mut o = json!({"role": role, "content": m.content});
            if !m.tool_calls.is_empty() {
                if m.content.is_empty() {
                    o["content"] = Value::Null;
                }
                o["tool_calls"] = m
                    .tool_calls
                    .iter()
                    .map(|c| {
                        json!({
                            "id": c.id,
                            "type": "function",
                            "function": {"name": c.name, "arguments": c.arguments.to_string()},
                        })
                    })
                    .collect();
            }
            if let Some(id) = &m.tool_call_id {
                o["tool_call_id"] = json!(id);
            }
            o
        })
        .collect();
    let mut b = json!({
        "model": req.model,
        "messages": messages,
        "max_tokens": CHAT_MAX_TOKENS,
        "venice_parameters": {
            "include_venice_system_prompt": false,
            "strip_thinking_response": true,
        },
    });
    if !req.tools.is_empty() {
        b["tools"] = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    },
                })
            })
            .collect();
    }
    for (k, v) in &req.params {
        b[k] = v.clone();
    }
    b
}

/// The model's message from a chat answer, its tool calls' arguments parsed.
pub fn chat_reply(v: &Value) -> Result<Message> {
    let m = v
        .pointer("/choices/0/message")
        .ok_or_else(|| other(format!("Venice sent no message: {v}")))?;
    let content = m
        .get("content")
        .and_then(Value::as_str)
        .map(strip_thinking)
        .unwrap_or_default();
    let tool_calls = m
        .get("tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let f = c.get("function")?;
            let args = f.get("arguments");
            let arguments = match args {
                Some(Value::String(t)) if t.trim().is_empty() => json!({}),
                Some(Value::String(t)) => {
                    serde_json::from_str(t).unwrap_or_else(|_| Value::String(t.clone()))
                }
                Some(a) => a.clone(),
                None => json!({}),
            };
            Some(ToolCall {
                id: c
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                name: f.get("name")?.as_str()?.to_string(),
                arguments,
            })
        })
        .collect();
    Ok(Message {
        tool_calls,
        ..Message::new(Role::Assistant, content)
    })
}

/// Most a chat round can cost: every character sent a token, tools included, and the whole
/// answer used.
pub fn chat_quote(req: &Request, (input, output): (f64, f64)) -> Quote {
    let mut chars = 0;
    for m in &req.messages {
        chars += m.content.chars().count();
        for c in &m.tool_calls {
            chars += c.name.len() + c.arguments.to_string().chars().count();
        }
    }
    for t in &req.tools {
        chars += t.name.len() + t.description.chars().count() + t.parameters.to_string().len();
    }
    Quote {
        amount: (chars as f64 * input + CHAT_MAX_TOKENS as f64 * output) / 1e6,
        unit: "USD".into(),
        units: None,
        unit_name: None,
    }
}

pub fn text_body(req: &Request) -> Value {
    let mut b = json!({
        "model": req.model,
        "messages": [{"role": "user", "content": req.prompt.clone().unwrap_or_default()}],
        "max_tokens": MAX_TOKENS,
        "venice_parameters": {
            "include_venice_system_prompt": false,
            "strip_thinking_response": true,
        },
    });
    for (k, v) in &req.params {
        b[k] = v.clone();
    }
    b
}

/// Models that think out loud may still send their thinking along.
fn strip_thinking(text: &str) -> String {
    let t = match text.rfind("</think>") {
        Some(i) => &text[i + "</think>".len()..],
        None => text,
    };
    t.trim().to_string()
}

/// USD per million tokens (in, out) from a `type=text` model list.
pub fn text_rates(list: &Value, id: &str) -> Option<(f64, f64)> {
    let m = list
        .get("data")?
        .as_array()?
        .iter()
        .find(|m| m.get("id").and_then(Value::as_str) == Some(id))?;
    let p = m.pointer("/model_spec/pricing")?;
    Some((
        p.pointer("/input/usd")?.as_f64()?,
        p.pointer("/output/usd")?.as_f64()?,
    ))
}

/// Most a request can cost: every character a token, and the whole answer used.
pub fn text_quote(req: &Request, (input, output): (f64, f64)) -> Quote {
    let chars = req.prompt.as_deref().unwrap_or("").chars().count() as f64;
    Quote {
        amount: (chars * input + MAX_TOKENS as f64 * output) / 1e6,
        unit: "USD".into(),
        units: None,
        unit_name: None,
    }
}

/// What a chat answer cost, from its `usage`.
pub fn text_cost(answer: &Value, (input, output): (f64, f64)) -> Option<Quote> {
    let used = |k: &str| {
        answer
            .pointer(&format!("/usage/{k}"))
            .and_then(Value::as_f64)
    };
    let (i, o) = (used("prompt_tokens")?, used("completion_tokens")?);
    Some(Quote {
        amount: (i * input + o * output) / 1e6,
        unit: "USD".into(),
        units: Some(i + o),
        unit_name: Some("tokens".into()),
    })
}

/// USD for one image from a Venice model list entry: per resolution or flat, plus any charge
/// for input images past the ones included.
pub fn image_price(list: &Value, id: &str, resolution: Option<&str>, inputs: usize) -> Option<f64> {
    let m = list
        .get("data")?
        .as_array()?
        .iter()
        .find(|m| m.get("id").and_then(Value::as_str) == Some(id))?;
    let spec = m.get("model_spec")?;
    let pricing = spec.get("pricing")?;
    let usd = |v: &Value| v.get("usd").and_then(Value::as_f64);
    let res = resolution.or_else(|| {
        spec.pointer("/constraints/defaultResolution")
            .and_then(Value::as_str)
    });
    let base = res
        .and_then(|r| pricing.get("resolutions")?.get(r))
        .and_then(usd)
        .or_else(|| pricing.get("generation").and_then(usd))
        .or_else(|| pricing.get("inpaint").and_then(usd))?;
    let extra = match pricing.get("inputImages") {
        Some(ii) => {
            let included = ii.get("included").and_then(Value::as_u64).unwrap_or(1) as usize;
            let each = ii.get("additional").and_then(usd).unwrap_or(0.0);
            each * inputs.saturating_sub(included) as f64
        }
        None => 0.0,
    };
    Some(base + extra)
}

/// Path and body for an image request.
pub fn image_body(req: &Request) -> Result<(&'static str, Value, Vec<usize>)> {
    let mut images = vec![];
    let mut refs = vec![];
    for (i, r) in req.references.iter().enumerate() {
        let f = format!("references[{i}]");
        if r.kind != MediaKind::Image {
            return Err(PluginError::new(
                ErrorKind::Validation,
                "only images go to an image model",
            )
            .field(f)
            .into());
        }
        images.push(data_url(&r.path, &f)?);
        refs.push(i);
    }
    let mut b = Map::new();
    b.insert(
        "prompt".into(),
        json!(req.prompt.clone().unwrap_or_default()),
    );
    if let Some(a) = &req.aspect {
        b.insert("aspect_ratio".into(), json!(a));
    }
    if let Some(r) = &req.resolution {
        b.insert("resolution".into(), json!(r));
    }
    let path = if images.is_empty() {
        b.insert("model".into(), json!(req.model));
        b.insert("format".into(), json!("png"));
        if let Some(s) = req.seed {
            b.insert("seed".into(), json!(s));
        }
        "/image/generate"
    } else {
        b.insert("modelId".into(), json!(format!("{}-edit", req.model)));
        b.insert("images".into(), json!(images));
        b.insert("output_format".into(), json!("png"));
        "/image/multi-edit"
    };
    for (k, v) in &req.params {
        // Only /image/generate has a watermark to hide.
        if k == "hide_watermark" && !images.is_empty() {
            continue;
        }
        b.insert(k.clone(), v.clone());
    }
    Ok((path, Value::Object(b), refs))
}

/// Request fields Venice names differently.
fn field(name: &str, idx: Option<usize>, refs: &[usize]) -> String {
    match name {
        "reference_image_urls" => match idx {
            Some(i) => format!("references[{}]", refs.get(i).copied().unwrap_or(i)),
            None => "references".into(),
        },
        "image_url" => "start_frame".into(),
        "end_image_url" => "end_frame".into(),
        "aspect_ratio" => "aspect".into(),
        "audio_url" => "references".into(),
        "images" => match idx {
            Some(i) => format!("references[{}]", refs.get(i).copied().unwrap_or(i)),
            None => "references".into(),
        },
        "modelId" => "model".into(),
        "prompt" | "duration" | "resolution" | "model" | "seed" => name.into(),
        other => format!("params.{other}"),
    }
}

/// The first zod-style error inside `details`, with where it is.
fn first_detail(v: &Value, path: &mut Vec<String>) -> Option<(Vec<String>, String)> {
    let obj = v.as_object()?;
    if let Some(msg) = obj
        .get("_errors")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
    {
        return Some((path.clone(), msg.to_string()));
    }
    for (k, child) in obj {
        if k == "_errors" {
            continue;
        }
        path.push(k.clone());
        if let Some(hit) = first_detail(child, path) {
            return Some(hit);
        }
        path.pop();
    }
    None
}

pub fn map_error(status: u16, body: &Value, refs: &[usize]) -> PluginError {
    let text = body.to_string().to_lowercase();
    let kind =
        if text.contains("content policy") || text.contains("content_policy") || status == 422 {
            ErrorKind::ContentPolicy
        } else {
            match status {
                401 | 403 => ErrorKind::Auth,
                402 | 429 => ErrorKind::Quota,
                404 => ErrorKind::NotFound,
                400 => ErrorKind::Validation,
                _ => ErrorKind::Other,
            }
        };
    let top = body
        .get("error")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| match body {
            Value::String(s) if !s.is_empty() => s.chars().take(300).collect(),
            _ => format!("Venice answered HTTP {status}"),
        });
    let detail = body
        .get("details")
        .and_then(|d| first_detail(d, &mut vec![]));
    let Some((path, msg)) = detail else {
        return PluginError::new(kind, top);
    };
    let idx = path.get(1).and_then(|s| s.parse().ok());
    let f = path.first().map(|n| field(n, idx, refs));
    let mut e = PluginError::new(kind, format!("{top}: {msg}"));
    e.field = f;
    e
}

fn split(job: &str) -> Result<(&str, &str)> {
    job.split_once('#')
        .ok_or_else(|| PluginError::new(ErrorKind::NotFound, format!("no job {job}")).into())
}

fn duration(req: &Request) -> String {
    format!("{}s", req.duration.unwrap_or(5.0).round() as i64)
}

/// The audio here is the soundtrack, every line mixed in at its time, so the prompt says who in
/// the pictures says each one and from when, for the right lips to move.
fn spoken(prompt: Option<&str>, lines: &[SpokenLine]) -> Option<String> {
    let lines: Vec<String> = lines
        .iter()
        .map(|l| {
            let (how, words) = delivery(&l.text);
            let mut about = vec![];
            if !l.shown_in.is_empty() {
                about.push(format!("in {}", l.shown_in.join(" and ")));
            }
            about.extend(how.iter().map(|h| h.to_string()));
            let mut said = l.who.clone();
            if !about.is_empty() {
                said += &format!(" ({})", about.join(", "));
            }
            if let Some(at) = l.at {
                said += &format!(" from {at:.1}s");
            }
            format!("{said}: \"{words}\"")
        })
        .collect();
    if lines.is_empty() {
        return prompt.map(Into::into);
    }
    let said = format!(
        "{}\nThe audio holds these lines; each person's lips move only while their own line plays.",
        lines.join("\n")
    );
    Some(match prompt {
        Some(p) if !p.trim().is_empty() => format!("{}\n{said}", p.trim_end()),
        _ => said,
    })
}

pub fn body(req: &Request) -> Result<(Map<String, Value>, Vec<usize>)> {
    if req.op != Op::VideoGenerate {
        return Err(PluginError::new(
            ErrorKind::Unsupported,
            format!(
                "the Venice plugin does video.generate, image.generate and text.generate, not {}",
                req.op
            ),
        )
        .field("op")
        .into());
    }
    let mut m = Map::new();
    m.insert("model".into(), json!(req.model));
    m.insert("duration".into(), json!(duration(req)));
    if let Some(r) = &req.resolution {
        m.insert("resolution".into(), json!(r));
    }
    if let Some(a) = &req.aspect {
        m.insert("aspect_ratio".into(), json!(a));
    }
    if let Some(p) = spoken(req.prompt.as_deref(), &req.lines) {
        m.insert("prompt".into(), json!(p));
    }
    let mut images = vec![];
    let mut refs = vec![];
    let mut audio = None;
    for (i, r) in req.references.iter().enumerate() {
        let f = format!("references[{i}]");
        match r.kind {
            MediaKind::Image => {
                images.push(picture_url(&r.path, &f, 1920)?);
                refs.push(i);
            }
            MediaKind::Audio if audio.is_none() => audio = Some(data_url(&r.path, &f)?),
            MediaKind::Audio => {
                return Err(
                    PluginError::new(ErrorKind::Validation, "Venice takes one audio clip")
                        .field(f)
                        .into(),
                );
            }
            _ => {
                return Err(PluginError::new(
                    ErrorKind::Validation,
                    "Venice takes images and audio",
                )
                .field(f)
                .into());
            }
        }
    }
    // Venice won't take a start or end frame beside references, so with references they go as
    // two more pictures, named in the prompt. Close to the frame, not exactly on it.
    let with_refs = !images.is_empty();
    let mut frames = vec![];
    for (key, path, name, says) in [
        (
            "image_url",
            &req.start_frame,
            "start_frame",
            "is the first frame: the video opens on this picture and carries on from it",
        ),
        (
            "end_image_url",
            &req.end_frame,
            "end_frame",
            "is the last frame: the video ends on this picture",
        ),
    ] {
        let Some(p) = path else { continue };
        let url = picture_url(p, name, 1920)?;
        if with_refs {
            images.push(url);
            frames.push(format!("<Picture {}> {says}.", images.len()));
        } else {
            m.insert(key.into(), json!(url));
        }
    }
    if !frames.is_empty() {
        let prompt = m
            .get("prompt")
            .and_then(|p| p.as_str())
            .unwrap_or("")
            .trim_end();
        let said = frames.join("\n");
        let prompt = if prompt.is_empty() {
            said
        } else {
            format!("{prompt}\n{said}")
        };
        m.insert("prompt".into(), json!(prompt));
    }
    if !images.is_empty() {
        m.insert("reference_image_urls".into(), json!(images));
    }
    if let Some(a) = audio {
        m.insert("audio_url".into(), json!(a));
    }
    for (k, v) in &req.params {
        m.insert(k.clone(), v.clone());
    }
    Ok((m, refs))
}

#[async_trait]
impl Plugin for Venice {
    async fn describe(&self) -> Result<Description> {
        Ok(Description {
            name: "venice".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            protocol: PROTOCOL_VERSION,
            editor: false,
            app: String::new(),
            env: vec![KEY_VAR.into()],
            models: models(),
        })
    }

    async fn quote(&self, req: &Request) -> Result<Quote> {
        if req.op == Op::TextGenerate {
            return Ok(text_quote(req, self.text_rates(&req.model).await?));
        }
        if req.op == Op::TextChat {
            return Ok(chat_quote(req, self.text_rates(&req.model).await?));
        }
        if req.op == Op::ImageGenerate {
            return Ok(Quote {
                amount: self.image_price(req).await?,
                unit: "USD".into(),
                units: Some(1.0),
                unit_name: Some("image".into()),
            });
        }
        let mut b = json!({"model": req.model, "duration": duration(req)});
        if let Some(r) = &req.resolution {
            b["resolution"] = json!(r);
        }
        let r = self.post("/video/quote", &b).await?;
        let v = r.json();
        if r.status >= 300 {
            let mut e = map_error(r.status, &v, &[]);
            if e.field.is_none() && matches!(r.status, 400 | 404) {
                e.kind = ErrorKind::Validation;
                e.field = Some("model".into());
            }
            return Err(e.into());
        }
        let amount = v
            .get("quote")
            .and_then(Value::as_f64)
            .ok_or_else(|| other(format!("Venice's quote has no price: {v}")))?;
        Ok(Quote {
            amount,
            unit: "USD".into(),
            units: req.duration,
            unit_name: Some("s".into()),
        })
    }

    async fn run(&self, req: &Request, _output_dir: &Path) -> Result<String> {
        if req.op == Op::ImageGenerate {
            return self.image(req).await;
        }
        if req.op == Op::TextGenerate {
            return self.text(req).await;
        }
        if req.op == Op::TextChat {
            return self.chat(req).await;
        }
        let (b, refs) = body(req)?;
        let r = self.post("/video/queue", &Value::Object(b)).await?;
        let v = r.json();
        if r.status >= 300 {
            return Err(map_error(r.status, &v, &refs).into());
        }
        let id = v
            .get("queue_id")
            .and_then(Value::as_str)
            .ok_or_else(|| other(format!("Venice queued nothing: {v}")))?;
        let job = format!("{}#{id}", req.model);
        self.refs.lock().unwrap().insert(job.clone(), refs);
        Ok(job)
    }

    async fn poll(&self, job: &str) -> Result<Status> {
        let (model, id) = split(job)?;
        if let Some(d) = self.done.lock().unwrap().get(job) {
            let mut s = status(State::Done);
            if let Done::Text(_, cost) = d {
                s.cost = cost.clone();
            }
            return Ok(s);
        }
        if job.starts_with(IMAGE_JOB) || job.starts_with(TEXT_JOB) || job.starts_with(CHAT_JOB) {
            return Err(PluginError::new(ErrorKind::NotFound, format!("{job} is gone")).into());
        }
        let r = self
            .post("/video/retrieve", &json!({"model": model, "queue_id": id}))
            .await?;
        if r.status < 300 && r.content_type.starts_with("video/") {
            self.done
                .lock()
                .unwrap()
                .insert(job.into(), Done::Bytes(r.body));
            return Ok(status(State::Done));
        }
        let v = r.json();
        if r.status >= 300 {
            let refs = self
                .refs
                .lock()
                .unwrap()
                .get(job)
                .cloned()
                .unwrap_or_default();
            let e = map_error(r.status, &v, &refs);
            if e.kind == ErrorKind::NotFound {
                return Err(e.into());
            }
            return Ok(Status {
                state: State::Failed,
                progress: None,
                error: Some(e),
                cost: None,
            });
        }
        let st = v
            .get("status")
            .or_else(|| v.get("state"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_uppercase();
        Ok(match st.as_str() {
            "COMPLETED" | "SUCCEEDED" | "DONE" => {
                let url = v
                    .get("url")
                    .or_else(|| v.get("download_url"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| other(format!("Venice finished without a video: {v}")))?;
                self.done
                    .lock()
                    .unwrap()
                    .insert(job.into(), Done::Url(url.into()));
                status(State::Done)
            }
            "FAILED" | "ERROR" | "CANCELED" | "CANCELLED" | "EXPIRED" => Status {
                state: State::Failed,
                progress: None,
                error: Some(map_error(200, &v, &[])),
                cost: None,
            },
            "QUEUED" | "PENDING" => status(State::Queued),
            _ => {
                let mut s = status(State::Running);
                s.progress = v
                    .get("progress")
                    .and_then(Value::as_f64)
                    .map(|p| if p > 1.0 { p / 100.0 } else { p });
                s
            }
        })
    }

    async fn fetch(&self, job: &str, output_dir: &Path) -> Result<Outputs> {
        let done = self.done.lock().unwrap().remove(job).ok_or_else(|| {
            Error::from(PluginError::new(
                ErrorKind::NotFound,
                format!("{job} isn't done"),
            ))
        })?;
        let bytes = match done {
            Done::Bytes(b) => b,
            Done::Text(t, _) => t.into_bytes(),
            Done::Url(u) => self
                .http
                .get(u)
                .send()
                .await
                .and_then(|r| r.error_for_status())
                .map_err(|e| other(format!("download failed: {e}")))?
                .bytes()
                .await
                .map_err(|e| other(format!("download failed: {e}")))?
                .to_vec(),
        };
        let (file, kind) = if job.starts_with(IMAGE_JOB) {
            // Some models send JPEG or WebP; a .png name on those breaks whatever opens it.
            let ext = shotline_plugin::util::image_ext(&bytes).unwrap_or("png");
            (format!("out.{ext}"), MediaKind::Image)
        } else if job.starts_with(TEXT_JOB) {
            ("out.txt".to_string(), MediaKind::Data)
        } else if job.starts_with(CHAT_JOB) {
            ("reply.json".to_string(), MediaKind::Data)
        } else {
            ("out.mp4".to_string(), MediaKind::Video)
        };
        let io = |e: std::io::Error| other(e.to_string());
        std::fs::create_dir_all(output_dir).map_err(io)?;
        let data = job
            .starts_with(CHAT_JOB)
            .then(|| serde_json::from_slice(&bytes).ok())
            .flatten();
        std::fs::write(output_dir.join(&file), bytes).map_err(io)?;
        Ok(Outputs {
            outputs: vec![Output { file, kind }],
            data,
        })
    }

    async fn cancel(&self, _job: &str) -> Result<()> {
        Err(Error::Unsupported("cancel".into()))
    }

    async fn balance(&self) -> Result<Balance> {
        let r = self
            .send(self.http.get(format!("{}/api_keys/rate_limits", self.base)))
            .await?;
        let v = r.json();
        if r.status >= 300 {
            return Err(map_error(r.status, &v, &[]).into());
        }
        let b = v
            .pointer("/data/balances")
            .and_then(Value::as_object)
            .ok_or_else(|| other(format!("Venice sent no balances: {v}")))?;
        Ok(Balance {
            balances: b
                .iter()
                .filter_map(|(k, n)| {
                    let unit = match k.as_str() {
                        "USD" => "USD".to_string(),
                        k => format!("venice-{}", k.to_lowercase().replace('_', "-")),
                    };
                    Some(Amount {
                        amount: n.as_f64()?,
                        unit,
                    })
                })
                .collect(),
        })
    }
}

fn status(state: State) -> Status {
    Status {
        state,
        progress: None,
        error: None,
        cost: None,
    }
}
