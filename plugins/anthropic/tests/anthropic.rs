use anthropic::{Anthropic, Listed};
use serde_json::json;
use shotline_plugin::conformance::{self, Options};
use shotline_plugin::protocol::{ErrorKind, Message, Op, Request, Role, Tool, ToolCall};
use shotline_plugin::{Error, Plugin};
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn answer() -> serde_json::Value {
    json!({
        "type": "message",
        "role": "assistant",
        "content": [
            {"type": "thinking", "thinking": "", "signature": "sig"},
            {"type": "text", "text": "Looking."},
            {"type": "tool_use", "id": "toolu_1", "name": "shot_ls", "input": {"chapter": "1"}},
        ],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 1000, "output_tokens": 40,
                  "cache_creation_input_tokens": 2000, "cache_read_input_tokens": 0},
    })
}

async fn mock() -> MockServer {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("x-api-key", "k"))
        .and(header("anthropic-version", "2026-10-21"))
        .respond_with(ResponseTemplate::new(200).set_body_json(answer()))
        .mount(&s)
        .await;
    s
}

fn chat(model: &str) -> Request {
    Request {
        op: Op::TextChat,
        model: model.into(),
        messages: vec![
            Message::new(Role::System, "You are the co-director."),
            Message::new(Role::User, "list chapter 1"),
        ],
        tools: vec![Tool {
            name: "shot_ls".into(),
            description: "lists".into(),
            parameters: json!({}),
        }],
        ..Request::default()
    }
}

async fn sent(s: &MockServer) -> serde_json::Value {
    let r = s.received_requests().await.unwrap();
    serde_json::from_slice(&r.last().unwrap().body).unwrap()
}

#[test]
fn known_models_need_no_price() {
    assert_eq!(
        anthropic::parse_models(" claude-haiku-5-5 , claude-x=3/15, odd"),
        [
            Listed {
                id: "claude-haiku-5-5".into(),
                price: Some((0.1, 0.5))
            },
            Listed {
                id: "claude-x".into(),
                price: Some((3.0, 15.0))
            },
            Listed {
                id: "odd".into(),
                price: None
            },
        ]
    );
}

#[tokio::test]
async fn chat_with_tools() {
    let s = mock().await;
    let p = Anthropic::new(Some("k".into()), &s.uri(), None);
    let dir = tempfile::tempdir().unwrap();
    let r = chat("claude-sonnet-5-5");
    assert!(p.quote(&r).await.unwrap().amount > 8192.0 * 10.0 / 1e6);
    let job = p.run(&r, dir.path()).await.unwrap();
    let cost = p.poll(&job).await.unwrap().cost.unwrap();
    let want = ((1000.0 + 2000.0 * 1.25) * 2.0 + 40.0 * 10.0) / 1e6;
    assert!((cost.amount - want).abs() < 1e-12, "{cost:?}");
    let out = p.fetch(&job, &dir.path().join("o")).await.unwrap();
    let m: Message = serde_json::from_value(out.data.unwrap()).unwrap();
    assert_eq!(m.content, "Looking.");
    assert_eq!(m.tool_calls[0].id, "toolu_1");
    assert_eq!(m.tool_calls[0].arguments, json!({"chapter": "1"}));

    let body = sent(&s).await;
    assert_eq!(body["system"], "You are the co-director.");
    assert_eq!(
        body["messages"],
        json!([{"role": "user", "content": [{"type": "text", "text": "list chapter 1"}]}])
    );
    assert_eq!(body["tools"][0]["input_schema"], json!({"type": "object"}));
    assert_eq!(body["max_tokens"], 8192);
    assert_eq!(body["cache_control"]["type"], "ephemeral");
}

#[tokio::test]
async fn tool_answers_go_back_in_one_user_turn() {
    let s = mock().await;
    let p = Anthropic::new(Some("k".into()), &s.uri(), None);
    let dir = tempfile::tempdir().unwrap();
    let mut r = chat("claude-sonnet-5-5");
    let call = |id: &str| ToolCall {
        id: id.into(),
        name: "shot_ls".into(),
        arguments: json!({}),
    };
    r.messages.push(Message {
        tool_calls: vec![call("a"), call("b")],
        ..Message::new(Role::Assistant, "")
    });
    for id in ["a", "b"] {
        r.messages.push(Message {
            tool_call_id: Some(id.into()),
            ..Message::new(Role::Tool, format!("shots of {id}"))
        });
    }
    r.messages.push(Message::new(Role::User, "and chapter 2"));
    p.run(&r, dir.path()).await.unwrap();
    let body = sent(&s).await;
    let m = body["messages"].as_array().unwrap();
    assert_eq!(m.len(), 3, "{m:#?}");
    assert_eq!(m[1]["role"], "assistant");
    assert_eq!(
        m[1]["content"],
        json!([
            {"type": "tool_use", "id": "a", "name": "shot_ls", "input": {}},
            {"type": "tool_use", "id": "b", "name": "shot_ls", "input": {}},
        ])
    );
    assert_eq!(
        m[2]["content"],
        json!([
            {"type": "tool_result", "tool_use_id": "a", "content": "shots of a"},
            {"type": "tool_result", "tool_use_id": "b", "content": "shots of b"},
            {"type": "text", "text": "and chapter 2"},
        ])
    );
}

#[tokio::test]
async fn pictures_go_along_as_image_blocks() {
    let s = mock().await;
    let p = Anthropic::new(Some("k".into()), &s.uri(), None);
    let dir = tempfile::tempdir().unwrap();
    let pic = dir.path().join("paka.png");
    image::RgbImage::new(4, 4).save(&pic).unwrap();
    let mut r = chat("claude-haiku-5-5");
    r.messages[1].images = vec![pic, dir.path().join("gone.png")];
    p.run(&r, dir.path()).await.unwrap();
    let parts = sent(&s).await["messages"][0]["content"].clone();
    assert_eq!(parts[0]["type"], "image");
    assert_eq!(parts[0]["source"]["type"], "base64");
    assert_eq!(parts[0]["source"]["media_type"], "image/png");
    assert!(!parts[0]["source"]["data"].as_str().unwrap().is_empty());
    assert!(
        parts[1]["text"]
            .as_str()
            .unwrap()
            .starts_with("(picture left out:")
    );
    assert_eq!(parts[2], json!({"type": "text", "text": "list chapter 1"}));
}

#[tokio::test]
async fn a_refusal_is_a_content_policy_error() {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "content": [], "stop_reason": "refusal",
            "stop_details": {"type": "refusal", "category": null, "explanation": "Not this."},
            "usage": {"input_tokens": 10, "output_tokens": 0},
        })))
        .mount(&s)
        .await;
    let p = Anthropic::new(Some("k".into()), &s.uri(), None);
    let dir = tempfile::tempdir().unwrap();
    let Err(Error::Plugin(e)) = p.run(&chat("claude-opus-5-5"), dir.path()).await else {
        panic!("no error")
    };
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::ContentPolicy, "Not this.")
    );
}

#[tokio::test]
async fn errors_read_plainly() {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "type": "error",
            "error": {"type": "authentication_error", "message": "invalid x-api-key"},
        })))
        .mount(&s)
        .await;
    let p = Anthropic::new(Some("bad".into()), &s.uri(), None);
    let dir = tempfile::tempdir().unwrap();
    let Err(Error::Plugin(e)) = p.run(&chat("claude-opus-5-5"), dir.path()).await else {
        panic!("no error")
    };
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::Auth, "invalid x-api-key")
    );
    let Err(Error::Plugin(e)) = p.quote(&chat("claude-x")).await else {
        panic!("quoted a model with no price")
    };
    assert!(e.message.contains("ANTHROPIC_MODELS"), "{}", e.message);
}

#[tokio::test]
async fn text_generate_sends_the_prompt_alone() {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_partial_json(json!({
            "messages": [{"role": "user", "content": [{"type": "text", "text": "write a line"}]}]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "content": [{"type": "text", "text": "A line."}], "stop_reason": "end_turn",
            "usage": {"input_tokens": 3, "output_tokens": 3},
        })))
        .mount(&s)
        .await;
    let p = Anthropic::new(Some("k".into()), &s.uri(), None);
    let dir = tempfile::tempdir().unwrap();
    let r = Request {
        op: Op::TextGenerate,
        model: "claude-haiku-5-5".into(),
        prompt: Some("write a line".into()),
        ..Request::default()
    };
    let job = p.run(&r, dir.path()).await.unwrap();
    p.fetch(&job, dir.path()).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("out.txt")).unwrap(),
        "A line."
    );
}

#[tokio::test]
async fn passes_conformance() {
    let s = mock().await;
    let dir = tempfile::tempdir().unwrap();
    let opts = Options {
        run_jobs: true,
        ..Options::offline(dir.path())
    };
    let p = Anthropic::new(
        Some("k".into()),
        &s.uri(),
        Some(anthropic::parse_models("claude-haiku-5-5")),
    );
    let checks = conformance::check(&p, &opts).await;
    let failed: Vec<_> = checks.iter().filter(|c| c.problem.is_some()).collect();
    assert!(failed.is_empty(), "{failed:#?}");
}
