use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spore::agent::{Agent, State};
use spore::config::Fixture;
use spore::llm::openai::OpenAi;
use spore::llm::{Model, ModelError, Request};
use spore::tool::FixtureTools;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

// 仅监听系统分配的回环端口，每次响应后断开，方便逐轮检查请求。
async fn serve(listener: &TcpListener, status: u16, reply: &Value) -> Value {
    let (socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(socket);
    let mut length = 0;
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).await.unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
            length = n.trim().parse().unwrap();
        }
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await.unwrap();
    let body = reply.to_string();
    let response = format!(
        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    reader
        .get_mut()
        .write_all(response.as_bytes())
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn local() -> (TcpListener, OpenAi) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let model = OpenAi::new(&url, "local").unwrap();
    (listener, model)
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
async fn failures_are_classified_without_using_partial_content() {
    let (listener, mut model) = local().await;
    let request = Request {
        goal: "测试",
        tools: &[],
        previous: &[],
        feedback: None,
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
        (200, json!("x".repeat(1024 * 1024)), ModelError::TooLarge),
    ] {
        let (result, _) = tokio::join!(model.respond(request), serve(&listener, status, &reply));
        assert_eq!(result, Err(expected));
        assert!(model.usage().is_none());
    }
}
