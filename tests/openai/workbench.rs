use super::{Duration, TcpListener, Value, json, serve};
use spore::{
    kernel::runtime::Runtime,
    live::{Config, WorkbenchMode},
    llm::openai::ResponseIssue,
};
use std::sync::Arc;

#[tokio::test]
async fn workbench_allows_long_answers_but_respects_the_saved_ceiling() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = |output| {
        Config::workbench(
            &format!(
                "http://{}/v1/chat/completions",
                server.local_addr().unwrap()
            ),
            "test",
            dir.path().into(),
            vec![],
            8,
            output,
        )
    };
    assert!(cfg(16_384).is_ok() && cfg(16_385).is_err());
    let cfg = cfg(8192).unwrap();
    assert!(cfg.restricted(&[], 8, 8193).is_err());
    let answer = "长回答".repeat(1500);
    let reply = json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":answer}}]});
    let rt = Arc::new(Runtime::new(1, 1, 1, 1).unwrap());
    let run = cfg.run(&rt, cfg.client().unwrap(), "写文章", None, &[], 0);
    let (report, request) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(run, serve(&server, 200, &reply))
    })
    .await
    .unwrap();
    assert_eq!(request["max_tokens"], 8192);
    assert_eq!(report.unwrap().answer.unwrap(), answer);
}

#[tokio::test]
async fn daily_retries_only_explicit_truncation_within_authorized_limits() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config::workbench(
        &format!("http://{}/responses", server.local_addr().unwrap()),
        "test",
        dir.path().into(),
        vec![],
        4,
        512,
    )
    .unwrap();
    let truncated = json!({"status":"incomplete", "incomplete_details":{"reason":"max_output_tokens"},
        "usage":{"input_tokens":12,"output_tokens":64},
        "output":[{"type":"function_call","name":"read_text","call_id":"partial","arguments":"{}"}]});
    for (calls, reason, expected) in [
        (4, "max_output_tokens", 2),
        (1, "max_output_tokens", 1),
        (4, "content_filter", 1),
    ] {
        let rt = Arc::new(Runtime::new(1, 1, 1, 1).unwrap());
        let cfg = cfg.restricted(&[], calls, 64).unwrap();
        let mut response = truncated.clone();
        response["incomplete_details"]["reason"] = json!(reason);
        let mock = async {
            for i in 0..expected {
                let request = serve(&server, 200, &response).await;
                assert_eq!(request["max_output_tokens"], 64);
                assert!(request.get("tools").is_none());
                assert_eq!(request["input"][0]["content"][0]["text"], "写摘要");
                if i > 0 {
                    let feedback = request["input"][1]["content"].as_str().unwrap();
                    assert!(feedback.contains("截断") && !feedback.contains("脚本"));
                    assert!(!request.to_string().contains("partial"));
                }
            }
        };
        let run = cfg.run(&rt, cfg.client().unwrap(), "写摘要", None, &[], 0);
        let (report, ()) =
            tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(run, mock) })
                .await
                .unwrap();
        let report = report.unwrap();
        assert!(report.answer.is_err());
        assert_eq!(
            report.issue,
            Some(if reason == "content_filter" {
                ResponseIssue::ContentFilter
            } else {
                ResponseIssue::MaxOutputTokens
            })
        );
        assert_eq!(
            (report.model_calls, report.reads, report.confirmed_tokens),
            (expected, 0, 76 * expected as u64)
        );
        assert_eq!(rt.monitor.snapshot().handoffs, 0);
        assert_eq!(rt.monitor.snapshot().truncation_retries, expected - 1);
    }
}

fn read(id: &str, path: &str) -> Value {
    json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[
        {"id":id,"type":"function","function":{"name":"read_text","arguments":json!({"path":path}).to_string()}}
    ]}}]})
}

#[tokio::test]
async fn daily_keeps_the_selected_page_and_reuses_the_read_on_recovery() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("daily.txt"), "x".repeat(2048) + "下一页").unwrap();
    let cfg = Config::workbench(
        &format!("http://{}/", server.local_addr().unwrap()),
        "test",
        dir.path().into(),
        vec!["read_text".into()],
        3,
        256,
    )
    .unwrap()
    .with_workbench_settings(WorkbenchMode::Daily, Some(2))
    .unwrap();
    let rt = Arc::new(Runtime::new(1, 1, 1, 1).unwrap());
    let mock = async {
        let first = serve(&server, 200, &read("r1", "daily.txt")).await;
        assert_eq!(
            first["tools"][0]["function"]["parameters"]["properties"]["limit"]["maximum"],
            2048
        );
        let truncated = json!({"choices":[{"finish_reason":"length","message":{"role":"assistant","content":"丢弃此片段"}}]});
        let next = serve(&server, 200, &truncated).await;
        let result: Value =
            serde_json::from_str(next["messages"][2]["content"].as_str().unwrap()).unwrap();
        assert_eq!(result["next_offset"], 2048);
        let answer = json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"已核实第一页"}}]});
        let last = serve(&server, 200, &answer).await;
        assert_eq!(last["messages"][2], next["messages"][2]);
        assert_eq!(last["tools"], first["tools"]);
        assert_eq!(last["max_tokens"], 256);
        assert!(!last.to_string().contains("丢弃此片段"));
        assert!(!last.to_string().contains("下一页"));
    };
    let run = cfg.run(&rt, cfg.client().unwrap(), "核对资料", None, &[], 0);
    let (report, ()) =
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(run, mock) })
            .await
            .unwrap();
    let report = report.unwrap();
    assert_eq!(report.answer.unwrap(), "已核实第一页");
    assert_eq!(
        (report.model_calls, report.reads, report.issue),
        (3, 1, None)
    );
    assert_eq!(rt.monitor.snapshot().handoffs, 0);
}

#[tokio::test]
async fn deep_handoff_preserves_evidence_permissions_and_review_reservation() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "a".repeat(4090) + "证据更多").unwrap();
    std::fs::write(dir.path().join(".private"), "不可见").unwrap();
    let cfg = Config::workbench(
        &format!("http://{}/", server.local_addr().unwrap()),
        "test",
        dir.path().into(),
        vec!["read_text".into()],
        6,
        2048,
    )
    .unwrap()
    .restricted(&["read_text".into()], 6, 1600)
    .unwrap();
    assert!(
        cfg.clone()
            .with_workbench_settings(WorkbenchMode::Deep, Some(8))
            .is_err()
    );
    let cfg = cfg
        .with_workbench_settings(WorkbenchMode::Deep, None)
        .unwrap();
    let rt = Arc::new(Runtime::new(2, 1, 2, 1).unwrap());
    let free = rt.available();
    let mock = async {
        let truncated = json!({"choices":[{"finish_reason":"length","message":{"role":"assistant","content":"不完整的片段"}}]});
        for limit in [1024, 1536] {
            let body = serve(&server, 200, &truncated).await;
            assert_eq!(body["max_tokens"], limit);
            assert!(!body.to_string().contains("不完整的片段"));
        }
        let first = serve(&server, 200, &read("r1", "a.txt")).await;
        assert_eq!(first["max_tokens"], 1600);
        let spec = first["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["function"]["name"] == "read_text")
            .unwrap();
        assert_eq!(
            spec["function"]["parameters"]["properties"]["limit"]["maximum"],
            4096
        );
        let next = serve(&server, 200, &read("r2", ".private")).await;
        let messages = next["messages"].as_array().unwrap();
        let feedback = messages.last().unwrap()["content"].as_str().unwrap();
        assert!(
            feedback.contains("接力")
                && feedback.contains("read_text:1")
                && feedback.contains("截断2次")
        );
        assert!(next.to_string().contains("证据") && !next.to_string().contains("更多"));
        let answer = json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"已完成"}}]});
        let last = serve(&server, 200, &answer).await;
        assert!(last.get("tools").is_none());
        assert_eq!(last["max_tokens"], 1600);
        let data = last.to_string();
        assert!(data.contains("证据") && data.contains("Denied") && !data.contains("不可见"));
        assert!(data.contains("最后一次") && data.contains("原问题"));
    };
    let run = cfg.run(&rt, cfg.client().unwrap(), "原问题", None, &[], 1);
    let (report, ()) =
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(run, mock) })
            .await
            .unwrap();
    let report = report.unwrap();
    assert_eq!(report.answer.unwrap(), "已完成");
    assert_eq!(
        (report.model_calls, report.reads, report.unreported_calls),
        (5, 1, 5)
    );
    let snapshot = rt.monitor.snapshot();
    assert_eq!(
        (
            snapshot.handoffs,
            snapshot.truncation_retries,
            snapshot.tool_calls
        ),
        (2, 2, 2)
    );
    assert_eq!(snapshot.roots, 1);
    assert!(!serde_json::to_string(&snapshot).unwrap().contains("证据"));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    assert_eq!(rt.available(), free);
}
