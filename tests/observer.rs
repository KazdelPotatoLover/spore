//! 验证可选系统指令在 Chat/Responses 协议中的透传，以及轻量事件观测器。
use serde_json::{Value, json};
use spore::agent::{Agent, State, Task};
use spore::llm::openai::OpenAi;
use spore::observer::{Event, VecObserver};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn read_http_json(listener: &TcpListener) -> (tokio::net::TcpStream, Value) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = socket.read(&mut chunk).await.unwrap();
        assert!(n > 0);
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]);
    let len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < header_end + len {
        let n = socket.read(&mut chunk).await.unwrap();
        assert!(n > 0);
        buf.extend_from_slice(&chunk[..n]);
    }
    let body: Value = serde_json::from_slice(&buf[header_end..header_end + len]).unwrap();
    (socket, body)
}

async fn write_http_json(mut socket: tokio::net::TcpStream, body: &Value) {
    let bytes = serde_json::to_vec(body).unwrap();
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    socket.write_all(resp.as_bytes()).await.unwrap();
    socket.write_all(&bytes).await.unwrap();
}

#[tokio::test]
async fn system_prompt_and_observer_work_for_chat_and_responses() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // 1. Chat Completions 携带 system 消息
    let chat_srv = async {
        let (sock, body) = read_http_json(&listener).await;
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][0]["content"], "保持简洁");
        assert_eq!(body["messages"][1]["role"], "user");
        write_http_json(
            sock,
            &json!({
                "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "ok"}}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 2}
            }),
        )
        .await;
    };
    let mut model = OpenAi::new(&format!("http://{addr}/v1/chat/completions"), "m").unwrap();
    let mut tools = spore::tool::FixtureTools::default();
    let task = Task {
        id: "t-sys".into(),
        goal: "回答 ok".into(),
    };
    let observer = Arc::new(VecObserver::default());
    let mut agent = Agent::new(&task, 2, Instant::now() + Duration::from_secs(5));
    agent.set_system("保持简洁");
    agent.set_observer(observer.clone());
    tokio::join!(
        agent.run(&mut model, &mut tools, Instant::now, |s| s == "ok"),
        chat_srv
    );
    assert_eq!(agent.state(), &State::Completed("ok".into()));
    let events = observer.snapshot();
    assert!(events.iter().any(|e| matches!(e, Event::AgentStart { .. })));
    assert!(events.iter().any(|e| matches!(
        e,
        Event::ModelDone {
            billed_tokens: Some(12),
            ..
        }
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        Event::AgentEnd { state, .. } if state == "completed"
    )));

    // 2. Responses API 携带 instructions
    let resp_srv = async {
        let (sock, body) = read_http_json(&listener).await;
        assert_eq!(body["instructions"], "只输出数字");
        write_http_json(
            sock,
            &json!({
                "status": "completed",
                "output": [{"type": "message", "role": "assistant", "status": "completed",
                    "content": [{"type": "output_text", "text": "7"}]}],
                "usage": {"input_tokens": 8, "output_tokens": 1}
            }),
        )
        .await;
    };
    let mut resp_model = OpenAi::new(&format!("http://{addr}/v1/responses"), "m").unwrap();
    let mut agent2 = Agent::new(&task, 2, Instant::now() + Duration::from_secs(5));
    agent2.set_system("只输出数字");
    tokio::join!(
        agent2.run(&mut resp_model, &mut tools, Instant::now, |s| s == "7"),
        resp_srv
    );
    assert_eq!(agent2.state(), &State::Completed("7".into()));

    // 3. 验证显式可信 HTTP 网关与可配超时参数校验
    let trusted = OpenAi::new("http://api.example.internal/v1/chat/completions", "m")
        .unwrap()
        .with_timeout(Duration::from_secs(90))
        .unwrap();
    assert!(trusted.clone().with_api_key("sk-test").is_err());
    assert!(trusted.with_api_key_over_trusted_http("sk-test").is_ok());
    assert!(
        OpenAi::new("https://api.example.com/v1/responses", "m")
            .unwrap()
            .with_timeout(Duration::from_secs(0))
            .is_err()
    );

    // 4. 验证开启 truncation_retries 后，连续 finish_reason=length 会发送递增纠偏反馈并最终恢复
    let recover_srv = async {
        let (sock1, body1) = read_http_json(&listener).await;
        assert_eq!(body1["max_tokens"], 4096);
        write_http_json(
            sock1,
            &json!({
                "choices": [{"finish_reason": "length", "message": {"role": "assistant", "content": "未完成的很长推理..."}}],
                "usage": {"prompt_tokens": 100, "completion_tokens": 4096}
            }),
        )
        .await;
        let (sock2, body2) = read_http_json(&listener).await;
        assert_eq!(body2["max_tokens"], 6144);
        let fb1 = body2["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(fb1.contains("截断"));
        write_http_json(
            sock2,
            &json!({
                "choices": [{"finish_reason": "length", "message": {"role": "assistant", "content": "再次过长推理..."}}],
                "usage": {"prompt_tokens": 110, "completion_tokens": 6144}
            }),
        )
        .await;
        let (sock3, body3) = read_http_json(&listener).await;
        assert_eq!(body3["max_tokens"], 9216);
        let fb2 = body3["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(fb2.contains("连续两次"));
        assert_ne!(fb1, fb2);
        write_http_json(
            sock3,
            &json!({
                "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "done"}}],
                "usage": {"prompt_tokens": 120, "completion_tokens": 4}
            }),
        )
        .await;
    };
    let mut trunc_model = OpenAi::new(&format!("http://{addr}/v1/chat/completions"), "m").unwrap();
    spore::llm::Model::set_output_limit(&mut trunc_model, 4096);
    let mut agent3 = Agent::new(&task, 5, Instant::now() + Duration::from_secs(5));
    agent3.set_truncation_retries(2);
    tokio::join!(
        agent3.run(&mut trunc_model, &mut tools, Instant::now, |s| s == "done"),
        recover_srv
    );
    assert_eq!(agent3.state(), &State::Completed("done".into()));
    assert_eq!(agent3.model_calls(), 3);
}

#[tokio::test]
async fn chat_streaming_parses_sse_and_preserves_reasoning_content() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let sse_srv = async {
        // 第 1 轮：校验 stream=true + stream_options，流式返回 reasoning_content 与分片 tool_calls
        let (mut sock1, body1) = read_http_json(&listener).await;
        assert_eq!(body1["stream"], true);
        assert_eq!(body1["stream_options"]["include_usage"], true);
        let sse1 = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"reasoning_content\":\"先检查\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"工作区\",\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"ping\",\"arguments\":\"{\\\"x\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":15}}\n\n",
            "data: [DONE]\n\n"
        );
        sock1.write_all(sse1.as_bytes()).await.unwrap();

        // 第 2 轮：校验请求体中 assistant 消息完整透传 reasoning_content，随后流式返回终答
        let (mut sock2, body2) = read_http_json(&listener).await;
        let msgs = body2["messages"].as_array().unwrap();
        let assistant_msg = msgs
            .iter()
            .find(|m| m["role"] == "assistant")
            .expect("should contain assistant tool-call message");
        assert_eq!(assistant_msg["reasoning_content"], "先检查工作区");
        assert_eq!(assistant_msg["tool_calls"][0]["id"], "call_1");
        assert_eq!(assistant_msg["tool_calls"][0]["function"]["name"], "ping");
        assert_eq!(
            assistant_msg["tool_calls"][0]["function"]["arguments"],
            "{\"x\":1}"
        );
        let sse2 = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"确认完毕\",\"content\":\"o\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"k\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":40,\"completion_tokens\":5}}\n\n",
            "data: [DONE]\n\n"
        );
        sock2.write_all(sse2.as_bytes()).await.unwrap();
    };

    let mut model = OpenAi::new(&format!("http://{addr}/v1/chat/completions"), "m")
        .unwrap()
        .with_streaming(true)
        .unwrap()
        .with_reasoning_passthrough(true);
    let mut tools = spore::tool::FixtureTools::default();
    let task = Task {
        id: "t-sse".into(),
        goal: "流式工具调用后输出 ok".into(),
    };
    let observer = Arc::new(VecObserver::default());
    let mut agent = Agent::new(&task, 4, Instant::now() + Duration::from_secs(5));
    agent.set_observer(observer.clone());
    tokio::join!(
        agent.run(&mut model, &mut tools, Instant::now, |s| s == "ok"),
        sse_srv
    );
    assert_eq!(agent.state(), &State::Completed("ok".into()));
    assert_eq!(agent.model_calls(), 2);
    let events = observer.snapshot();
    assert!(events.iter().any(|e| matches!(
        e,
        Event::ModelDone {
            billed_tokens: Some(35),
            ..
        }
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        Event::ModelDone {
            billed_tokens: Some(45),
            ..
        }
    )));
}

#[tokio::test]
async fn truncation_permanently_clears_prior_reasoning_and_checkpoint_fires() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let srv = async {
        // 第 1 轮：返回工具调用与 reasoning_content
        let (sock1, body1) = read_http_json(&listener).await;
        assert_eq!(body1["max_tokens"], 12288);
        write_http_json(
            sock1,
            &json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {
                        "role": "assistant",
                        "reasoning_content": "第一轮长思维链",
                        "tool_calls": [{
                            "id": "c1",
                            "type": "function",
                            "function": {"name": "ping", "arguments": "{\"x\":1}"}
                        }]
                    }
                }],
                "usage": {"prompt_tokens": 10, "completion_tokens": 10}
            }),
        )
        .await;

        // 第 2 轮：应看到第一轮 reasoning_content，并模拟 length 截断
        let (sock2, body2) = read_http_json(&listener).await;
        assert!(body2.to_string().contains("第一轮长思维链"));
        write_http_json(
            sock2,
            &json!({
                "choices": [{
                    "finish_reason": "length",
                    "message": {"role": "assistant", "content": "截断前输出..."}
                }],
                "usage": {"prompt_tokens": 20, "completion_tokens": 12288}
            }),
        )
        .await;

        // 第 3 轮：max_tokens 封顶在 16384，旧思维链已永久清除，且携带截断纠偏反馈
        let (sock3, body3) = read_http_json(&listener).await;
        assert_eq!(body3["max_tokens"], 16384);
        let s3 = body3.to_string();
        assert!(!s3.contains("第一轮长思维链"));
        assert!(s3.contains("截断"));
        write_http_json(
            sock3,
            &json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {
                        "role": "assistant",
                        "reasoning_content": "恢复后新思路",
                        "tool_calls": [{
                            "id": "c2",
                            "type": "function",
                            "function": {"name": "ping", "arguments": "{\"x\":2}"}
                        }]
                    }
                }],
                "usage": {"prompt_tokens": 25, "completion_tokens": 10}
            }),
        )
        .await;

        // 第 4 轮：第 3 轮工具完成后触发 checkpoint_interval=3，既不回弹第一轮旧思维链，也清空恢复后思维链并注入阶段检查
        let (sock4, body4) = read_http_json(&listener).await;
        let s4 = body4.to_string();
        assert!(!s4.contains("第一轮长思维链"));
        assert!(!s4.contains("恢复后新思路"));
        assert!(s4.contains("阶段检查"));
        write_http_json(
            sock4,
            &json!({
                "choices": [{
                    "finish_reason": "stop",
                    "message": {"role": "assistant", "content": "ok"}
                }],
                "usage": {"prompt_tokens": 30, "completion_tokens": 4}
            }),
        )
        .await;
    };

    let mut model = OpenAi::new(&format!("http://{addr}/v1/chat/completions"), "m")
        .unwrap()
        .with_reasoning_passthrough(true);
    spore::llm::Model::set_output_limit(&mut model, 12288);
    let mut tools = spore::tool::FixtureTools::default();
    let task = Task {
        id: "t-prune".into(),
        goal: "测试思维链清理与阶段检查".into(),
    };
    let mut agent = Agent::new(&task, 6, Instant::now() + Duration::from_secs(5));
    agent.set_truncation_retries(2);
    agent.set_checkpoint_interval(3);
    tokio::join!(
        agent.run(&mut model, &mut tools, Instant::now, |s| s == "ok"),
        srv
    );
    assert_eq!(agent.state(), &State::Completed("ok".into()));
    assert_eq!(agent.model_calls(), 4);
}
