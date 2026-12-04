use std::cell::RefCell;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};
use shotline_protocol::{Message, Role, Tool, ToolCall};
use shotline_tools::agent::{Agent, Event, Hands, MOST_ROUNDS};
use shotline_tools::{Plan, plan, tools};

#[test]
fn every_tool_has_a_schema_and_a_plan() {
    let all = tools();
    assert_eq!(all.len(), 37);
    let mut names: Vec<_> = all.iter().map(|t| t.name).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 37);
    for t in &all {
        assert_eq!(t.schema.get("type"), Some(&json!("object")), "{}", t.name);
        assert_eq!(
            t.spends,
            t.schema
                .get("properties")
                .is_some_and(|p| p.get("confirm").is_some()),
            "{} spends only with confirm",
            t.name
        );
    }
    let p = |name: &str, args: Value| plan(name, args).unwrap();
    assert_eq!(
        p(
            "shot_add",
            json!({"chapter": "1", "prompt": "rain", "duration": 4})
        ),
        Plan::Run {
            args: ["shot", "add", "1", "--prompt", "rain", "--duration", "4"]
                .map(String::from)
                .to_vec(),
            spend: None
        }
    );
    assert_eq!(
        p("take", json!({"shot": "01-010", "confirm": true})),
        Plan::Run {
            args: vec!["take".into(), "01-010".into()],
            spend: Some(true)
        }
    );
    // Listing or adding a file doesn't spend; making one does.
    let spend = |args| match p("shot_image", args) {
        Plan::Run { spend, .. } => spend,
        _ => panic!(),
    };
    assert_eq!(spend(json!({"shot": "01-010"})), None);
    assert_eq!(
        spend(json!({"shot": "01-010", "generate": true})),
        Some(false)
    );
    assert_eq!(
        p("shot_ls", Value::Null),
        Plan::Run {
            args: vec!["shot".into(), "ls".into()],
            spend: None
        }
    );
    assert!(plan("shot_add", json!({"chapter": "1"})).is_err());
    assert!(plan("nope", Value::Null).is_err());
}

/// Answers from a script, one message a round, and runs tools by printing what they were.
struct Script {
    replies: RefCell<Vec<Message>>,
    seen: RefCell<Vec<Vec<Message>>>,
    ran: RefCell<Vec<Plan>>,
}

impl Script {
    fn new(replies: Vec<Message>) -> Script {
        Script {
            replies: RefCell::new(replies),
            seen: RefCell::default(),
            ran: RefCell::default(),
        }
    }
}

impl Hands for Script {
    fn chat(&self, messages: &[Message], tools: &[Tool]) -> Result<(Message, String), String> {
        assert!(tools.iter().all(|t| t.name != "init"));
        self.seen.borrow_mut().push(messages.to_vec());
        let mut r = self.replies.borrow_mut();
        if r.is_empty() {
            return Err("out of script".into());
        }
        Ok((r.remove(0), "$0.0001".into()))
    }

    fn run(&self, plan: &Plan) -> (bool, String) {
        self.ran.borrow_mut().push(plan.clone());
        match plan {
            Plan::Run {
                spend: Some(false), ..
            } => (true, "take of 01-010: $0.40".into()),
            Plan::Run { args, .. } => (true, args.join(" ")),
            _ => (false, "no".into()),
        }
    }
}

fn calls(calls: &[(&str, Value)]) -> Message {
    Message {
        tool_calls: calls
            .iter()
            .enumerate()
            .map(|(i, (n, a))| ToolCall {
                id: format!("c{i}"),
                name: n.to_string(),
                arguments: a.clone(),
            })
            .collect(),
        ..Message::new(Role::Assistant, "")
    }
}

#[test]
fn the_agent_works_a_round_at_a_time_and_only_prices_spending() {
    let tools = Agent::tools();
    let take = tools.iter().find(|t| t.name == "take").unwrap();
    assert!(take.parameters["properties"].get("confirm").is_none());
    assert!(!take.description.contains("confirm"));

    let h = Script::new(vec![
        calls(&[
            ("shot_ls", json!({"chapter": "1"})),
            // Asked to spend anyway; it only gets the price.
            ("take", json!({"shot": "01-010", "confirm": true})),
        ]),
        Message::new(
            Role::Assistant,
            "A take of 01-010 is waiting for you: $0.40.",
        ),
    ]);
    let mut a = Agent::new();
    let mut seen = vec![];
    a.ask(&h, "list and shoot", &AtomicBool::new(false), &mut |e| {
        seen.push(e)
    });
    let ran = h.ran.borrow();
    assert_eq!(
        ran[1],
        Plan::Run {
            args: vec!["take".into(), "01-010".into()],
            spend: Some(false)
        }
    );
    let price = seen
        .iter()
        .find_map(|e| match e {
            Event::Price { price, plan, about } => Some((price, plan, about)),
            _ => None,
        })
        .unwrap();
    assert_eq!(price.0, "take of 01-010: $0.40");
    assert_eq!(price.2, "Pricing a take of 01-010");
    assert!(matches!(
        price.1,
        Plan::Run {
            spend: Some(true),
            ..
        }
    ));
    assert!(seen.contains(&Event::Said(
        "A take of 01-010 is waiting for you: $0.40.".into()
    )));
    assert_eq!(
        seen.iter().filter(|e| matches!(e, Event::Cost(_))).count(),
        2
    );
    // The second round saw both answers, by call id.
    let second = &h.seen.borrow()[1];
    let answers: Vec<_> = second.iter().filter(|m| m.role == Role::Tool).collect();
    assert_eq!(answers[0].tool_call_id.as_deref(), Some("c0"));
    assert_eq!(answers[0].content, "shot ls 1");
    assert!(answers[1].content.contains("Nothing was spent"));
    assert_eq!(a.messages[0].role, Role::System);
    assert!(a.messages[0].content.contains("In the app"));
}

#[test]
fn it_stops_when_told_and_after_too_many_rounds() {
    let stop = AtomicBool::new(true);
    let h = Script::new(vec![]);
    let mut seen = vec![];
    Agent::new().ask(&h, "hi", &stop, &mut |e| seen.push(e));
    assert_eq!(seen, vec![Event::Stopped("stopped".into())]);

    let busy = (0..MOST_ROUNDS + 1)
        .map(|_| calls(&[("chapter_ls", json!({}))]))
        .collect();
    let h = Script::new(busy);
    let mut seen = vec![];
    Agent::new().ask(&h, "loop", &AtomicBool::new(false), &mut |e| seen.push(e));
    assert_eq!(h.ran.borrow().len(), MOST_ROUNDS);
    assert!(matches!(seen.last(), Some(Event::Stopped(s)) if s.contains("rounds")));

    // A bad call is answered, not run.
    let h = Script::new(vec![
        calls(&[("open_project", json!({"dir": "/x"})), ("nope", json!({}))]),
        Message::new(Role::Assistant, "ok"),
    ]);
    let mut a = Agent::new();
    a.ask(&h, "x", &AtomicBool::new(false), &mut |_| {});
    assert!(h.ran.borrow().is_empty());
    let answers: Vec<_> = a.messages.iter().filter(|m| m.role == Role::Tool).collect();
    assert!(answers[0].content.contains("open already"));
    assert!(answers[1].content.contains("no tool called nope"));
}

#[test]
fn a_long_talk_sends_only_its_last_asks_and_carries_on_later() {
    use shotline_tools::agent::KEEP_ASKS;
    let mut a = Agent::new();
    for i in 0..KEEP_ASKS + 3 {
        a.messages
            .push(Message::new(Role::User, format!("ask {i}")));
        a.messages.push(calls(&[("shot_ls", json!({}))]));
        a.messages.push(Message::tool("c0", "listed"));
        a.messages.push(Message::new(Role::Assistant, "ok"));
    }
    let w = a.window();
    assert_eq!(w[0].role, Role::System);
    assert_eq!(w[1].content, "ask 3");
    assert_eq!(w.len(), 1 + KEEP_ASKS * 4);

    // Kept without the system prompt, and carried on with today's.
    let kept = a.kept().to_vec();
    assert_eq!(kept[0].content, "ask 0");
    let b = Agent::resume(kept.clone());
    assert_eq!(b.messages[0], Agent::new().messages[0]);
    assert_eq!(&b.messages[1..], &kept[..]);
}
