//! text.chat in OpenAI's `/chat/completions` shape, which most providers take: Venice,
//! OpenAI, OpenRouter, Groq, Ollama and others.

use serde_json::{Value, json};
use shotline_protocol::{Message, Quote, Request, Role, ToolCall};

use crate::util::picture_url;

/// Long edge of a picture sent to a chat model; they shrink anything bigger anyway.
pub const PICTURE_SIDE: u32 = 1536;
/// What a picture is counted as in a quote, in tokens; about what the big models charge for one
/// that size.
pub const PICTURE_TOKENS: usize = 2000;

/// The messages and tools of a text.chat request. The caller adds the model's limits and
/// anything of its own.
pub fn body(req: &Request) -> Value {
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
            if !m.images.is_empty() {
                o["content"] = with_pictures(m);
            }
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
    let mut b = json!({"model": req.model, "messages": messages});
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
    b
}

/// A message's text and its pictures as content parts. One that can't be read is said so in
/// words rather than failing the round.
fn with_pictures(m: &Message) -> Value {
    let mut parts = vec![json!({"type": "text", "text": m.content})];
    for p in &m.images {
        match picture_url(p, "images", PICTURE_SIDE) {
            Ok(url) => parts.push(json!({"type": "image_url", "image_url": {"url": url}})),
            Err(e) => parts.push(
                json!({"type": "text", "text": format!("(picture left out: {})", e.message)}),
            ),
        }
    }
    Value::Array(parts)
}

/// Models that think out loud may still send their thinking along.
pub fn strip_thinking(text: &str) -> String {
    let t = match text.rfind("</think>") {
        Some(i) => &text[i + "</think>".len()..],
        None => text,
    };
    t.trim().to_string()
}

/// The model's message from an answer, its tool calls' arguments parsed.
pub fn reply(v: &Value) -> Result<Message, String> {
    let m = v
        .pointer("/choices/0/message")
        .ok_or_else(|| format!("no message in the answer: {v}"))?;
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
            let arguments = match f.get("arguments") {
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

/// Characters sent: every message and every tool, for an upper bound on the tokens.
pub fn sent_chars(req: &Request) -> usize {
    let mut chars = 0;
    for m in &req.messages {
        chars += m.content.chars().count() + m.images.len() * PICTURE_TOKENS;
        for c in &m.tool_calls {
            chars += c.name.len() + c.arguments.to_string().chars().count();
        }
    }
    for t in &req.tools {
        chars += t.name.len() + t.description.chars().count() + t.parameters.to_string().len();
    }
    chars
}

/// Most a round can cost at (in, out) USD per million tokens: a token a character sent, and
/// `max` tokens back.
pub fn quote(req: &Request, (input, output): (f64, f64), max: u64) -> Quote {
    Quote {
        amount: (sent_chars(req) as f64 * input + max as f64 * output) / 1e6,
        unit: "USD".into(),
        units: None,
        unit_name: None,
    }
}

/// What an answer cost, from its `usage`.
pub fn cost(answer: &Value, (input, output): (f64, f64)) -> Option<Quote> {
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
