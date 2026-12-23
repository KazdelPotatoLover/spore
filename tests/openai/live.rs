use super::{receive_checked, send};
use serde_json::{Value, json};
use std::{
    fs,
    process::{Command, Output},
    time::Duration,
};
use tokio::net::TcpListener;

fn launch(endpoint: &str, calls: usize, expected: &str) -> Output {
    launch_with(endpoint, calls, expected, "")
}

fn launch_with(endpoint: &str, calls: usize, expected: &str, extra: &str) -> Output {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("work");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("entry.txt"), "首笔 39，另见 bill.txt").unwrap();
    fs::write(dir.join("bill.txt"), "第二笔 74").unwrap();
    fs::write(tmp.path().join("model.toml"),format!(
        "endpoint='{endpoint}'\nmodel='deepseek-flash'\nworkspace='work'\nmax_calls={calls}\nmax_output_tokens=256\n{extra}"
    )).unwrap();
    Command::new(env!("CARGO_BIN_EXE_spore"))
        .env_clear()
        .env("SPORE_API_KEY", "test-only")
        .current_dir(&dir)
        .args([
            "run",
            "--config",
            "../model.toml",
            "--goal",
            "从 entry.txt 开始核对费用",
            "--expect",
            expected,
        ])
        .output()
        .unwrap()
}

#[tokio::test]
async fn incomplete_response_reports_usage_and_category_without_accepting_partial_text() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/responses", listener.local_addr().unwrap());
    let child = tokio::task::spawn_blocking(move || launch(&endpoint, 4, "113"));
    let server = async {
        let (socket, _, _) = receive_checked(&listener, Some("Bearer test-only")).await;
        send(socket,200,&json!({
            "status":"incomplete", "incomplete_details":{"reason":"max_output_tokens"},
            "usage":{"input_tokens":40,"output_tokens":256},
            "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"113"}]}],
            "error":{"message":"不可回显"}
        })).await;
    };
    let (out, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(child, server)
    })
    .await
    .unwrap();
    let out = out.unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    let log = String::from_utf8(out.stderr).unwrap();
    assert!(log.contains("model_calls=1 reads=0 confirmed_tokens=296 unreported_calls=0"));
    assert!(log.contains("reason=Model(Protocol)"));
    assert!(log.contains("response_issue=MaxOutputTokens"));
    assert!(!log.contains("test-only") && !log.contains("113") && !log.contains("不可回显"));
}

#[tokio::test]
async fn cli_checks_answer_locally_after_two_dependent_reads() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/responses", listener.local_addr().unwrap());
    let child = tokio::task::spawn_blocking(move || launch(&endpoint, 4, "113"));
    let server = async {
        for n in 0..4 {
            let (socket, body, _) = receive_checked(&listener, Some("Bearer test-only")).await;
            assert_eq!(body["model"], "deepseek-flash");
            assert_eq!(body["max_output_tokens"], 256);
            assert_eq!(body["tools"].as_array().unwrap().len(), 1);
            assert_eq!(body["tools"][0]["name"], "read_text");
            assert!(!body.to_string().contains("test-only"));
            assert!(!body.to_string().contains("113"));
            let items = &body["input"];
            let receipt = |i: usize| {
                serde_json::from_str::<Value>(items[i]["output"].as_str().unwrap()).unwrap()
            };
            if n > 0 {
                assert_eq!(receipt(2)["text"], "首笔 39，另见 bill.txt");
            }
            if n > 1 {
                assert_eq!(receipt(4)["text"], "第二笔 74");
            }
            if n == 3 {
                assert_eq!(items[5]["content"], "112");
                assert!(items[6]["content"].as_str().unwrap().contains("未通过"));
            }
            let item = if n < 2 {
                let path = if n == 0 { "entry.txt" } else { "bill.txt" };
                json!({"type":"function_call","call_id":format!("c{n}"),"name":"read_text","arguments":json!({"path":path}).to_string()})
            } else {
                let text = if n == 2 { "112" } else { "113" };
                json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]})
            };
            send(socket,200,&json!({"status":"completed","output":[item],"usage":{"input_tokens":20,"output_tokens":4}})).await;
        }
    };
    let (output, ()) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(child, server)
    })
    .await
    .unwrap();
    let output = output.unwrap();
    let summary = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{summary}");
    assert_eq!(output.stdout, b"113\n");
    assert!(summary.contains("model_calls=4 reads=2"));
    assert!(summary.contains("confirmed_tokens=96"));
    assert!(!summary.contains("test-only"));
}

#[tokio::test]
async fn cli_stops_at_budget_and_keeps_rejected_text_off_stdout() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let child = tokio::task::spawn_blocking(move || launch(&endpoint, 1, "113"));
    let server = async {
        let (socket, body, _) = receive_checked(&listener, Some("Bearer test-only")).await;
        assert_eq!(body["max_tokens"], 256);
        assert!(!body.to_string().contains("113"));
        send(socket,200,&json!({"choices":[{"message":{"role":"assistant","content":"wrong-answer"},"finish_reason":"stop"}]})).await;
    };
    let (o, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(child, server)
    })
    .await
    .unwrap();
    let o = o.unwrap();
    assert!(!o.status.success());
    assert!(o.stdout.is_empty());
    let err = String::from_utf8(o.stderr).unwrap();
    assert!(err.contains("RejectedAnswer"));
    assert!(!err.contains("wrong-answer"));
    assert!(err.contains("unreported_calls=1"));
}

#[tokio::test]
async fn cli_only_advertises_selected_tools_and_rejects_bad_lists() {
    for (config, expected) in [
        ("tools=[]", vec![]),
        ("tools=['find']", vec!["find"]),
        ("tools=['read_text','find']", vec!["read_text", "find"]),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/responses", listener.local_addr().unwrap());
        let child = tokio::task::spawn_blocking(move || launch_with(&endpoint, 1, "113", config));
        let server = async {
            let (socket, body, _) = receive_checked(&listener, Some("Bearer test-only")).await;
            let specs = body["tools"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            assert_eq!(
                specs
                    .iter()
                    .map(|t| t["name"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                expected
            );
            assert!(specs.iter().all(|t| t["strict"] == false));
            if expected.is_empty() {
                assert!(body.get("tools").is_none());
            }
            send(socket,200,&json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"113"}]}]})).await;
        };
        let (output, ()) = tokio::time::timeout(Duration::from_secs(4), async {
            tokio::join!(child, server)
        })
        .await
        .unwrap();
        assert!(output.unwrap().status.success());
    }
    for invalid in ["tools=['find','find']", "tools=['not_registered']"] {
        let o = launch_with("http://127.0.0.1/responses", 1, "113", invalid);
        assert!(!o.status.success() && o.stdout.is_empty());
        let err = String::from_utf8(o.stderr).unwrap();
        assert!(err.contains("tools") && !err.contains("model_calls="));
    }
}

#[test]
fn invalid_live_inputs_fail_before_sending() {
    for (endpoint, calls) in [
        ("http://192.0.2.1/responses", 1),
        ("http://127.0.0.1/responses", 0),
        ("http://127.0.0.1/responses", 25),
    ] {
        let o = launch(endpoint, calls, "113");
        let err = String::from_utf8(o.stderr).unwrap();
        assert!(!o.status.success() && o.stdout.is_empty());
        assert!(!err.contains("test-only"));
        assert!(
            !err.contains("model_calls=") && !err.contains("用法"),
            "{err}"
        );
    }
}
