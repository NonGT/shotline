use openai::{Listed, OpenAi};
use serde_json::json;
use shotline_plugin::conformance::{self, Options};
use shotline_plugin::protocol::{ErrorKind, Message, Op, Request, Role, Tool};
use shotline_plugin::{Error, Plugin};
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn answer() -> serde_json::Value {
    json!({
        "choices": [{"message": {
            "role": "assistant",
            "content": "Looking.",
            "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": {"name": "shot_ls", "arguments": "{\"chapter\":\"1\"}"},
            }],
        }}],
        "usage": {"prompt_tokens": 3000, "completion_tokens": 40},
    })
}

async fn mock() -> MockServer {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(header("authorization", "Bearer k"))
        .respond_with(ResponseTemplate::new(200).set_body_json(answer()))
        .mount(&s)
        .await;
    s
}

fn chat(model: &str) -> Request {
    Request {
        op: Op::TextChat,
        model: model.into(),
        messages: vec![Message::new(Role::User, "list chapter 1")],
        tools: vec![Tool {
            name: "shot_ls".into(),
            description: "lists".into(),
            parameters: json!({}),
        }],
        ..Request::default()
    }
}

fn priced() -> Option<Vec<Listed>> {
    Some(openai::parse_models("gpt-x=0.1/0.5, other"))
}

#[test]
fn models_come_with_prices_or_without() {
    assert_eq!(
        openai::parse_models(" a=1/2 ,b, c=oops ,"),
        [
            Listed {
                id: "a".into(),
                price: Some((1.0, 2.0)),
                tools: true,
                images: true
            },
            Listed {
                id: "b".into(),
                price: None,
                tools: true,
                images: true
            },
            Listed {
                id: "c".into(),
                price: None,
                tools: true,
                images: true
            },
        ]
    );
    // OpenRouter's list: USD a token, and which models take tools.
    let l = openai::models_from_list(&json!({"data": [
        {"id": "x/one", "pricing": {"prompt": "0.000001", "completion": "0.000004"},
         "supported_parameters": ["tools", "temperature"],
         "architecture": {"input_modalities": ["text", "image"]}},
        {"id": "x/two", "supported_parameters": ["temperature"]},
        {"id": "gpt-plain"},
    ]}));
    assert_eq!(l[0].price, Some((1.0, 4.0)));
    assert!(l[0].tools && l[0].images);
    assert!(!l[2].images);
    assert_eq!((l[1].price, l[1].tools), (None, false));
    assert_eq!((l[2].price, l[2].tools), (None, true));
    assert!(openai::is_local("http://localhost:11434/v1"));
    assert!(openai::is_local("http://127.0.0.1:1234/v1"));
    assert!(!openai::is_local("https://openrouter.ai/api/v1"));
}

#[tokio::test]
async fn chat_with_tools() {
    let s = mock().await;
    let p = OpenAi::new(Some("k".into()), &s.uri(), priced()).with_local(false);
    let dir = tempfile::tempdir().unwrap();
    let r = chat("gpt-x");
    let chars = 14 + 7 + 5 + 2;
    let q = p.quote(&r).await.unwrap().amount;
    assert!(
        (q - (chars as f64 * 0.1 + 4096.0 * 0.5) / 1e6).abs() < 1e-12,
        "{q}"
    );
    let job = p.run(&r, dir.path()).await.unwrap();
    let cost = p.poll(&job).await.unwrap().cost.unwrap();
    assert!(
        (cost.amount - (3000.0 * 0.1 + 40.0 * 0.5) / 1e6).abs() < 1e-12,
        "{cost:?}"
    );
    let out = p.fetch(&job, &dir.path().join("o")).await.unwrap();
    assert_eq!(out.outputs[0].file, "reply.json");
    let m: Message = serde_json::from_value(out.data.unwrap()).unwrap();
    assert_eq!(m.tool_calls[0].name, "shot_ls");
    assert_eq!(m.tool_calls[0].arguments, json!({"chapter": "1"}));

    let sent = &s.received_requests().await.unwrap()[0];
    let body: serde_json::Value = serde_json::from_slice(&sent.body).unwrap();
    assert_eq!(body["model"], "gpt-x");
    assert_eq!(body["tools"][0]["function"]["name"], "shot_ls");
    assert_eq!(body["max_tokens"], 4096);
}

#[tokio::test]
async fn a_model_without_a_price_says_how_to_give_it_one() {
    let s = mock().await;
    let p = OpenAi::new(Some("k".into()), &s.uri(), priced()).with_local(false);
    let Err(Error::Plugin(e)) = p.quote(&chat("other")).await else {
        panic!("quoted a model with no price")
    };
    assert_eq!(e.kind, ErrorKind::Validation);
    assert!(e.message.contains("OPENAI_MODELS"), "{}", e.message);
    assert!(s.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn the_list_comes_from_the_server_without_openai_models() {
    let s = mock().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [
            {"id": "r/one", "pricing": {"prompt": "0.000001", "completion": "0.000002"},
             "supported_parameters": ["tools"]},
        ]})))
        .expect(1)
        .mount(&s)
        .await;
    let p = OpenAi::new(Some("k".into()), &s.uri(), None).with_local(false);
    let d = p.describe().await.unwrap();
    let chats: Vec<_> = d.models.iter().filter(|m| m.op == Op::TextChat).collect();
    assert_eq!(chats.len(), 1);
    assert_eq!(chats[0].id, "r/one");
    assert!(chats[0].tools);
    assert_eq!(d.optional_env, ["OPENAI_BASE_URL", "OPENAI_MODELS"]);
    let q = p.quote(&chat("r/one")).await.unwrap().amount;
    assert!(q > 0.0);
}

#[tokio::test]
async fn a_local_server_is_free_and_needs_no_key() {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_partial_json(json!({"model": "llama"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(answer()))
        .mount(&s)
        .await;
    let base = format!("{}/v1", s.uri());
    let p = OpenAi::new(None, &base, Some(openai::parse_models("llama")));
    let r = chat("llama");
    assert_eq!(p.quote(&r).await.unwrap().amount, 0.0);
    let dir = tempfile::tempdir().unwrap();
    let job = p.run(&r, dir.path()).await.unwrap();
    assert_eq!(p.poll(&job).await.unwrap().cost.unwrap().amount, 0.0);
    let sent = &s.received_requests().await.unwrap()[0];
    assert!(sent.headers.get("authorization").is_none());
}

#[tokio::test]
async fn errors_read_plainly() {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "error": {"message": "Incorrect API key provided", "type": "invalid_request_error"}
        })))
        .mount(&s)
        .await;
    let p = OpenAi::new(Some("bad".into()), &s.uri(), priced());
    let dir = tempfile::tempdir().unwrap();
    let Err(Error::Plugin(e)) = p.run(&chat("gpt-x"), dir.path()).await else {
        panic!("no error")
    };
    assert_eq!(e.kind, ErrorKind::Auth);
    assert_eq!(e.message, "Incorrect API key provided");
}

#[tokio::test]
async fn text_generate_sends_the_prompt_as_one_message() {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_partial_json(json!({
            "messages": [{"role": "user", "content": "write a line"}]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{"message": {"role": "assistant", "content": "<think>hm</think> A line."}}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 3},
        })))
        .mount(&s)
        .await;
    let p = OpenAi::new(Some("k".into()), &s.uri(), priced()).with_local(false);
    let dir = tempfile::tempdir().unwrap();
    let r = Request {
        op: Op::TextGenerate,
        model: "gpt-x".into(),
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
    let p = OpenAi::new(
        Some("k".into()),
        &s.uri(),
        priced().map(|mut l| {
            l.truncate(1);
            l
        }),
    )
    .with_local(false);
    let checks = conformance::check(&p, &opts).await;
    let failed: Vec<_> = checks.iter().filter(|c| c.problem.is_some()).collect();
    assert!(failed.is_empty(), "{failed:#?}");
}

#[tokio::test]
async fn its_settings_reach_describe_but_its_key_does_not() {
    use shotline_plugin::discovery::{Found, Source, describe_all};
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(".env");
    let found = Found {
        name: "openai".into(),
        exec: env!("CARGO_BIN_EXE_shotline-plugin-openai").into(),
        args: vec![],
        source: Source::Path,
        skipped: vec![],
    };
    let ids = async || -> Vec<String> {
        let e = describe_all(vec![found.clone()], &dir.path().join("cache"), &env).await;
        let d = e[0].description.as_ref().unwrap();
        d.models
            .iter()
            .filter(|m| m.op == Op::TextChat)
            .map(|m| m.id.clone())
            .collect()
    };
    std::fs::write(
        &env,
        "OPENAI_API_KEY=secret\nOPENAI_BASE_URL=http://127.0.0.1:9\nOPENAI_MODELS=one=1/2\n",
    )
    .unwrap();
    assert_eq!(ids().await, ["one"]);
    let cached = std::fs::read_to_string(dir.path().join("cache/openai.json")).unwrap();
    assert!(!cached.contains("secret"), "{cached}");
    // A changed setting is asked about again, not taken from the cache.
    std::fs::write(&env, "OPENAI_MODELS=one=1/2,two=1/2\n").unwrap();
    assert_eq!(ids().await, ["one", "two"]);
}

#[tokio::test]
async fn pictures_go_along_as_content_parts() {
    let s = mock().await;
    let p = OpenAi::new(Some("k".into()), &s.uri(), priced()).with_local(false);
    let dir = tempfile::tempdir().unwrap();
    let pic = dir.path().join("paka.png");
    std::fs::write(&pic, b"png").unwrap();
    let mut r = chat("gpt-x");
    r.messages[0].images = vec![pic, dir.path().join("gone.png")];
    let with = p.quote(&r).await.unwrap().amount;
    r.messages[0].images.truncate(1);
    assert!(with > p.quote(&r).await.unwrap().amount);
    r.messages[0].images.push(dir.path().join("gone.png"));
    p.run(&r, dir.path()).await.unwrap();
    let sent = &s.received_requests().await.unwrap()[0];
    let body: serde_json::Value = serde_json::from_slice(&sent.body).unwrap();
    let parts = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(parts[0], json!({"type": "text", "text": "list chapter 1"}));
    assert_eq!(parts[1]["type"], "image_url");
    assert!(
        parts[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    assert!(
        parts[2]["text"]
            .as_str()
            .unwrap()
            .starts_with("(picture left out:")
    );
}
