use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spore::agent::{Agent, State};
use spore::config::Fixture;
use spore::llm::openai::OpenAi;
use spore::llm::{Model, ModelError, Request};
use spore::tool::FixtureTools;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

#[path = "openai/live.rs"]
mod live;
#[path = "openai/research.rs"]
mod research;
#[path = "openai/responses.rs"]
mod responses;
#[path = "openai/sessions.rs"]
mod sessions;
#[cfg(feature = "console")]
#[path = "openai/workbench.rs"]
mod workbench;

// 仅监听系统分配的回环端口，每次响应后断开，方便逐轮检查请求。
async fn receive(listener: &TcpListener) -> (TcpStream, Value, usize) {
    receive_checked(listener, None).await
}

async fn receive_checked(
    listener: &TcpListener,
    expected: Option<&str>,
) -> (TcpStream, Value, usize) {
    let (socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(socket);
    let mut length = 0;
    let mut authorized = false;
    let mut messages = false;
    let mut version = false;
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).await.unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
            length = n.trim().parse().unwrap();
        }
        if line.starts_with("POST /v1/messages ") {
            messages = true;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("authorization") || name.eq_ignore_ascii_case("x-api-key")
            {
                assert_eq!(name.eq_ignore_ascii_case("x-api-key"), messages);
                assert!(!authorized && Some(value.trim()) == expected);
                authorized = true;
            } else if name.eq_ignore_ascii_case("anthropic-version") {
                assert_eq!(value.trim(), "2023-06-01");
                version = true;
            }
        }
    }
    assert_eq!(version, messages);
    assert_eq!(authorized, expected.is_some());
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await.unwrap();
    (
        reader.into_inner(),
        serde_json::from_slice(&bytes).unwrap(),
        length,
    )
}

async fn send(mut socket: TcpStream, status: u16, reply: &Value) {
    let body = reply.to_string();
    let response = format!(
        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await.unwrap();
}

async fn serve(listener: &TcpListener, status: u16, reply: &Value) -> Value {
    let (socket, input, _) = receive(listener).await;
    send(socket, status, reply).await;
    input
}

async fn local() -> (TcpListener, OpenAi) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let model = OpenAi::new(&url, "local").unwrap();
    (listener, model)
}

#[tokio::test]
async fn bearer_is_explicit_and_never_part_of_the_payload() {
    let (listener, model) = local().await;
    for key in ["", "  ", "bad key", "bad\nheader"] {
        assert!(model.clone().with_api_key(key).is_err());
    }
    let mut model = model.with_api_key("test-only").unwrap();
    model.set_output_limit(128);
    let server = async {
        let (socket, input, _) = receive_checked(&listener, Some("Bearer test-only")).await;
        assert_eq!(input["max_tokens"], 128);
        assert!(!input.to_string().contains("test-only"));
        send(socket, 401, &json!({"error":"不可回显的响应"})).await;
    };
    let (result, ()) = tokio::join!(
        model.respond(Request {
            goal: "测试",
            ..Default::default()
        }),
        server
    );
    assert_eq!(result, Err(ModelError::Unauthorized));
}

#[tokio::test]
async fn messages_routes_auth_history_tools_and_truncation() {
    use spore::llm::{Exchange, Turn};
    use spore::tool::{ToolResult, Tools};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut model = OpenAi::new(
        &format!("http://{}/v1/messages", listener.local_addr().unwrap()),
        "test",
    )
    .unwrap()
    .with_api_key("fixture-secret")
    .unwrap();
    model.set_output_limit(8192);
    let tools = FixtureTools::default();
    let request = Request {
        goal: "计算",
        dialogue: &[("介绍", "你好")],
        system: Some("简洁"),
        tools: tools.definitions(),
        ..Default::default()
    };
    let server = async |reply: Value| {
        let (socket, body, _) = receive_checked(&listener, Some("fixture-secret")).await;
        assert_eq!(body["max_tokens"], 8192);
        assert_eq!(body["system"], "简洁");
        assert!(!body.to_string().contains("fixture-secret"));
        assert_eq!(body["tools"][0]["name"], "fixture_sum");
        assert!(body["tools"][0]["input_schema"].is_object());
        assert_eq!(
            body["messages"][1],
            json!({"role":"assistant","content":"你好"})
        );
        send(socket, 200, &reply).await;
        body
    };
    let tool = json!({"type":"tool_use","id":"call1","name":"fixture_sum","input":{"a":17,"b":25}});
    let reply = json!({"type":"message","role":"assistant","stop_reason":"tool_use","content":[{"type":"thinking","thinking":"private"},tool]});
    let (result, _) = tokio::join!(model.respond(request), server(reply.clone()));
    let Turn::ToolCalls { mut calls, .. } = result.unwrap() else {
        panic!()
    };
    let previous = [Exchange {
        call: calls.remove(0),
        result: ToolResult {
            call_id: "call1".into(),
            outcome: Ok(json!(42)),
        },
    }];
    let finished = json!({"type":"message","role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"42"}],"usage":{"input_tokens":10,"output_tokens":2}});
    let (result, body) = tokio::join!(
        model.respond(Request {
            previous: &previous,
            ..request
        }),
        server(finished)
    );
    assert_eq!(body["messages"][3]["content"][0], tool);
    assert_eq!(body["messages"][4]["content"][0]["tool_use_id"], "call1");
    assert_eq!(body["messages"][4]["content"][0]["content"], "42");
    assert!(!body.to_string().contains("private"));
    assert_eq!(result, Ok(Turn::Final { text: "42".into() }));
    assert_eq!(model.confirmed_usage(), (1, 12));
    let mut partial = reply;
    partial["stop_reason"] = json!("max_tokens");
    let (result, _) = tokio::join!(model.respond(request), server(partial));
    assert_eq!(result, Err(ModelError::Protocol));
    assert!(model.output_truncated());
}

#[tokio::test]
async fn native_tool_round_trip() {
    let f = Fixture::read(&include_bytes!("fixtures/sum_once.json")[..]).unwrap();
    let (listener, mut model) = local().await;
    let server = async {
        let call = json!({"id":"c1","type":"function","function":{"name":"fixture_sum","arguments":r#"{"a":17,"b":25}"#}});
        let first = serve(
            &listener,
            200,
            &json!({"choices":[{"finish_reason":"tool_calls","message":{
                "role":"assistant", "content":"不是最终答案", "tool_calls":[call]
            }}]}),
        )
        .await;
        assert_eq!(first["model"], "local");
        assert_eq!(
            first["messages"],
            json!([{"role":"user","content":f.task.goal}])
        );
        let spec = &first["tools"][0]["function"];
        assert_eq!(spec["name"], "fixture_sum");
        assert_eq!(spec["parameters"]["required"], json!(["a", "b"]));
        let second = serve(&listener, 200, &json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"42"}}],"usage":{"prompt_tokens":12,"completion_tokens":3}})).await;
        let messages = &second["messages"];
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["content"], "不是最终答案");
        assert_eq!(messages[1]["tool_calls"][0], call);
        assert_eq!(
            messages[2],
            json!({"role":"tool","tool_call_id":"c1","content":"42"})
        );
    };
    let mut agent = Agent::new(&f.task, 2, Instant::now() + Duration::from_secs(5));
    let mut tools = FixtureTools::default();
    let run = agent.run(&mut model, &mut tools, Instant::now, |s| s == "42");
    tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(run, server) })
        .await
        .unwrap();
    assert_eq!(agent.state(), &State::Completed("42".into()));
    assert_eq!(tools.executions(), 1);
    let usage = model.usage().unwrap();
    assert_eq!((usage.prompt_tokens, usage.completion_tokens), (12, 3));
}
#[tokio::test]
async fn sixteen_batches_keep_the_first_clue_and_each_call_pair() {
    let (listener, mut model) = local().await;
    let task = spore::agent::Task {
        id: "series".into(),
        goal: "初值 2，每轮累加轮号，返回首项和第 16 项之积。".into(),
    };
    let server = async {
        for n in 0..=16 {
            let (socket, input, _) = receive(&listener).await;
            let m = input["messages"].as_array().unwrap();
            assert_eq!(m[0]["content"], task.goal);
            // 第 1 批多一个失败调用；后续批次刻意复用同一 ID。
            assert_eq!(
                m.len(),
                1 + 2 * n + usize::from(n > 0),
                "第 {} 次请求",
                n + 1
            );
            let mut last = 2;
            for i in 1..=n {
                let offset = if i == 1 { 1 } else { 2 * i };
                let batch = &m[offset];
                assert_eq!(batch["role"], "assistant");
                assert_eq!(
                    batch["tool_calls"].as_array().unwrap().len(),
                    1 + usize::from(i == 1)
                );
                assert_eq!(batch["tool_calls"][0]["id"], "sum");
                assert_eq!(m[offset + 1]["tool_call_id"], "sum");
                last = m[offset + 1]["content"]
                    .as_str()
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                assert_eq!(last, 2 + i * (i + 1) / 2);
            }
            if n > 0 {
                assert_eq!(m[3]["tool_call_id"], "bad");
                assert_eq!(m[3]["content"], r#"{"error":"InvalidArguments"}"#);
            }
            let choice = if n == 16 {
                let first = m[2]["content"].as_str().unwrap().parse::<usize>().unwrap();
                json!({"finish_reason":"stop","message":{"role":"assistant","content":(first*last).to_string()}})
            } else {
                let call = |id: &str, args: Value| {
                    json!({"id":id,"type":"function","function":{
                    "name":"fixture_sum","arguments":args.to_string()}})
                };
                let mut calls = vec![call("sum", json!({"a":last,"b":n+1}))];
                if n == 0 {
                    calls.push(call("bad", json!({})));
                }
                json!({"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":calls}})
            };
            send(socket, 200, &json!({"choices":[choice]})).await;
        }
    };
    let mut agent = Agent::new(&task, 17, Instant::now() + Duration::from_secs(5));
    let mut tools = FixtureTools::default();
    let run = agent.run(&mut model, &mut tools, Instant::now, |s| s == "414");
    tokio::time::timeout(Duration::from_secs(6), async { tokio::join!(run, server) })
        .await
        .unwrap();
    assert_eq!(agent.state(), &State::Completed("414".into()));
    assert_eq!((tools.executions(), agent.model_calls()), (16, 17));
}

#[tokio::test]
async fn visible_notes_and_rejected_answers_stay_in_order() {
    let f = Fixture::read(&include_bytes!("fixtures/sum_once.json")[..]).unwrap();
    let (listener, mut model) = local().await;
    let server = async {
        let candidate = |text: &str| json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":text}}]});
        serve(&listener, 200, &candidate("41")).await;
        let call = json!({"id":"c","type":"function","function":{"name":"fixture_sum","arguments":json!({"a":17,"b":25}).to_string()}});
        let second = serve(&listener,200,&json!({"choices":[{"finish_reason":"tool_calls","message":{
            "role":"assistant","content":"重新核算","reasoning_content":"不属于公开消息","tool_calls":[call]}}]})).await;
        let m = &second["messages"];
        assert_eq!(m[1], json!({"role":"assistant","content":"41"}));
        assert_eq!(m[2]["role"], "user");
        assert!(m[2]["content"].as_str().unwrap().contains("未通过"));
        let third = serve(&listener, 200, &candidate("40")).await;
        let fourth = serve(&listener, 200, &candidate("42")).await;
        let messages = fourth["messages"].as_array().unwrap();
        assert_eq!(&messages[..3], m.as_array().unwrap());
        assert_eq!(&messages[..5], third["messages"].as_array().unwrap());
        assert_eq!(
            messages[3],
            json!({"role":"assistant","content":"重新核算","tool_calls":[call]})
        );
        assert_eq!(messages[4]["content"], "42");
        assert_eq!(messages[5]["content"], "40");
        assert_eq!(messages[6], m[2]);
    };
    let mut agent = Agent::new(&f.task, 4, Instant::now() + Duration::from_secs(5));
    let mut tools = FixtureTools::default();
    let run = agent.run(&mut model, &mut tools, Instant::now, |s| s == "42");
    tokio::time::timeout(Duration::from_secs(6), async { tokio::join!(run, server) })
        .await
        .unwrap();
    assert_eq!(agent.state(), &State::Completed("42".into()));
    assert_eq!(tools.executions(), 1);
}

#[tokio::test]
async fn oversized_declared_response_is_rejected_without_reading_the_body() {
    let (listener, mut model) = local().await;
    let server = async {
        let (mut socket, _, _) = receive(&listener).await;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1048577\r\n\r\n")
            .await
            .unwrap();
    };
    let (reply, ()) = tokio::join!(
        model.respond(Request {
            goal: "测试",
            ..Default::default()
        }),
        server
    );
    assert_eq!(reply, Err(ModelError::TooLarge));
}

#[tokio::test]
async fn response_without_declared_length_is_bounded_while_reading() {
    let (listener, mut model) = local().await;
    let server = async {
        let (mut socket, _, _) = receive(&listener).await;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        socket.write_all(&vec![b' '; (1 << 20) + 1]).await.unwrap();
    };
    let (reply, ()) = tokio::join!(
        model.respond(Request {
            goal: "测试",
            ..Default::default()
        }),
        server
    );
    assert_eq!(reply, Err(ModelError::TooLarge));
}

#[tokio::test]
async fn failures_are_classified_without_using_partial_content() {
    let (listener, mut model) = local().await;
    let request = Request {
        goal: "测试",
        ..Default::default()
    };
    let truncated = json!({"choices":[{"finish_reason":"length","message":{"role":"assistant","content":"42"}}]});
    let bad_args = json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[
        {"type":"function", "id":"c", "function":{"name":"fixture_sum","arguments":"{"}}
    ]}}]});
    for (status, reply, expected) in [
        (401, json!("不应回显"), ModelError::Unauthorized),
        (429, json!({}), ModelError::RateLimited),
        (503, json!({}), ModelError::Unavailable),
        (400, json!({}), ModelError::Rejected),
        (200, truncated, ModelError::Protocol),
        (200, bad_args, ModelError::Protocol),
    ] {
        let (result, _) = tokio::join!(model.respond(request), serve(&listener, status, &reply));
        assert_eq!(result, Err(expected));
        assert!(model.usage().is_none());
    }
}
