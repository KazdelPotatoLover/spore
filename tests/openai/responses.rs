use super::{receive, send};
use serde_json::{Value, json};
use spore::{
    agent::{Agent, State},
    config::Fixture,
    llm::{
        Model, ModelError, Request,
        openai::{OpenAi, ResponseIssue},
    },
    tool::FixtureTools,
};
use std::time::{Duration, Instant};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
};

async fn setup() -> (TcpListener, OpenAi) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!(
        "http://{}/api/openai/responses",
        listener.local_addr().unwrap()
    );
    let model = OpenAi::new(&endpoint, "deepseek-flash").unwrap();
    (listener, model)
}

// 拆开事件，验证只在完整终态派发，不执行 delta 内的半截参数。
async fn stream(mut socket: TcpStream, events: &[Value]) {
    socket
        .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
    for event in events {
        let data = format!(
            "event: {}\r\ndata: {event}\r\n\r\n",
            event["type"].as_str().unwrap()
        );
        for part in data.as_bytes().chunks(17) {
            socket.write_all(part).await.unwrap();
        }
    }
}

fn completed(output: Value) -> Value {
    json!({"type":"response.completed","response":{"status":"completed","output":output,"usage":{"input_tokens":35,"output_tokens":6}}})
}

#[tokio::test]
async fn responses_round_trip_uses_call_id_and_only_public_history() {
    let (listener, mut model) = setup().await;
    model.set_output_limit(256);
    let fixture = Fixture::read(&include_bytes!("../fixtures/sum_once.json")[..]).unwrap();
    let mut agent = Agent::new(&fixture.task, 2, Instant::now() + Duration::from_secs(5));
    let mut tools = FixtureTools::default();
    let server = async {
        let (socket, first, _) = receive(&listener).await;
        assert_eq!(first["model"], "deepseek-flash");
        assert_eq!(first["stream"], true);
        assert_eq!(first["store"], false);
        assert_eq!(first["max_output_tokens"], 256);
        assert_eq!(first["input"][0]["content"][0]["text"], fixture.task.goal);
        assert_eq!(first["tools"][0]["name"], "fixture_sum");
        assert_eq!(first["tools"][0]["type"], "function");
        assert!(first.get("messages").is_none());
        let call = json!({"type":"function_call","id":"fc_a","name":"fixture_sum","call_id":"c1","arguments":json!({"a":17,"b":25}).to_string()});
        stream(socket,&[json!({"type":"response.function_call_arguments.delta","delta":"{"}),completed(json!([
            {"type":"reasoning","summary":[{"text":"不回送"}]},
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":"计算中"}]},call
        ]))]).await;
        let (socket, second, _) = receive(&listener).await;
        let items = second["input"].as_array().unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[0], first["input"][0]);
        assert_eq!(items[1], json!({"role":"assistant","content":"计算中"}));
        assert_eq!(items[2]["type"], "function_call");
        assert_eq!(items[2]["call_id"], "c1");
        assert_eq!(
            items[3],
            json!({"type":"function_call_output","call_id":"c1","output":"42"})
        );
        stream(socket,&[completed(json!([{"type":"message","role":"assistant","content":[{"type":"output_text","text":"42"}]}]))]).await;
    };
    let run = agent.run(&mut model, &mut tools, Instant::now, |s| s == "42");
    tokio::time::timeout(Duration::from_secs(6), async { tokio::join!(run, server) })
        .await
        .unwrap();
    assert_eq!(agent.state(), &State::Completed("42".into()));
    assert_eq!(
        (
            tools.executions(),
            agent.model_calls(),
            model.billed_tokens()
        ),
        (1, 2, Some(41))
    );
}

#[tokio::test]
async fn rejected_terminals_keep_only_confirmed_usage() {
    let (listener, mut model) = setup().await;
    let incomplete = json!({"type":"response.incomplete","response":{
        "status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},
        "usage":{"input_tokens":63,"output_tokens":512},
        "output":[{"type":"function_call","name":"read_text","call_id":"a","arguments":"{}"}]
    }});
    let bad_call = completed(
        json!([{"type":"function_call","call_id":"b","name":"read_text","arguments":"{"}]),
    );
    let failed = json!({"type":"response.failed","response":{
        "status":"failed","usage":{"input_tokens":12,"output_tokens":0},
        "error":{"message":"不可回显的网关消息"}
    }});
    for (event, issue, expected) in [
        (incomplete, ResponseIssue::MaxOutputTokens, (1, 575)),
        (bad_call, ResponseIssue::InvalidToolCall, (2, 616)),
        (failed, ResponseIssue::Failed, (3, 628)),
        (
            json!({"type":"response.output_text.delta","delta":"879"}),
            ResponseIssue::MissingTerminal,
            (3, 628),
        ),
    ] {
        let server = async {
            let (socket, _, _) = receive(&listener).await;
            stream(socket, &[event]).await;
        };
        let (result, ()) = tokio::join!(model.respond(Request::default()), server);
        assert_eq!(result, Err(ModelError::Protocol));
        assert_eq!(model.response_issue(), Some(issue));
        assert_eq!(model.confirmed_usage(), expected);
    }
    assert!(model.usage().is_none());
    let server =
        async {
            let (socket, _, _) = receive(&listener).await;
            send(socket,200,&json!({"status":"completed","output":[{
            "type":"message","role":"assistant","content":[{"type":"output_text","text":"ok"}]
        }]})).await;
        };
    let (result, ()) = tokio::join!(model.respond(Request::default()), server);
    assert!(result.is_ok());
    assert_eq!(model.response_issue(), None);
    assert_eq!(model.confirmed_usage(), (3, 628));
}

#[tokio::test]
async fn empty_sse_heartbeat_before_split_terminal_is_not_an_answer() {
    let (listener, mut model) = setup().await;
    let server = async {
        let (mut socket, _, _) = receive(&listener).await;
        let response = json!({"status":"completed","usage":{"input_tokens":20,"output_tokens":2},
            "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"879"}]}]});
        let wire = format!(
            concat!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                ": keepalive\r\ndata:\r\n\r\nevent: response.completed\r\n",
                "data: {{\"type\":\"response.completed\",\r\ndata: \"response\":{}}}\r\n\r\ndata: [DONE]\r\n\r\n"
            ),
            response
        );
        socket.write_all(wire.as_bytes()).await.unwrap();
    };
    let (result, ()) = tokio::join!(model.respond(Request::default()), server);
    assert_eq!(result, Ok(spore::llm::Turn::Final { text: "879".into() }));
    assert_eq!(model.confirmed_usage(), (1, 22));
}

#[tokio::test]
async fn partial_events_and_incomplete_calls_never_become_answers() {
    let (listener, mut model) = setup().await;
    for event in [
        json!({"type":"response.output_text.delta","delta":"42"}),
        json!({"type":"response.incomplete","response":{"status":"incomplete"}}),
        completed(json!([{"type":"function_call","call_id":"c","name":"x","arguments":"{"}])),
        completed(
            json!([{"type":"message","role":"assistant","content":[{"type":"refusal","refusal":"不可用"}]}]),
        ),
    ] {
        let server = async {
            let (socket, _, _) = receive(&listener).await;
            stream(socket, &[event]).await
        };
        let (r, ()) = tokio::join!(model.respond(Request::default()), server);
        assert_eq!(r, Err(ModelError::Protocol));
    }
    let server = async {
        let (socket, _, _) = receive(&listener).await;
        send(socket, 200, &json!({"status":"incomplete","output":[]})).await
    };
    let (r, ()) = tokio::join!(model.respond(Request::default()), server);
    assert_eq!(r, Err(ModelError::Protocol));
}
