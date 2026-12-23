use super::*;

fn find(arguments: serde_json::Value) -> ToolCall {
    ToolCall {
        id: "q".into(),
        name: "find".into(),
        arguments,
    }
}

#[tokio::test]
async fn one_tool_lists_or_filters_without_leaving_the_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("work");
    fs::create_dir_all(root.join("d")).unwrap();
    fs::write(tmp.path().join("hidden.txt"), "不公开").unwrap();
    fs::write(root.join("d/bill.txt"), "42").unwrap();
    fs::write(root.join("notes.md"), "memo").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(tmp.path(), root.join("outside")).unwrap();
    let granted = AtomicBool::new(true);
    let policy = |n: &str| n == "find" && granted.load(Ordering::Relaxed);
    let tools = Registry::new(&root, &policy).unwrap();
    assert_eq!(
        tools
            .definitions()
            .iter()
            .map(|s| s.name)
            .collect::<Vec<_>>(),
        ["find"]
    );
    assert_eq!(
        tools.invoke(&read("notes.md")).await.outcome,
        Err(ToolError::UnknownTool)
    );
    let list = tools.invoke(&find(json!({}))).await.outcome.unwrap();
    assert_eq!(
        list,
        json!({"matches":[{"path":"d","kind":"dir"},{"path":"notes.md","kind":"file"}],"truncated":false})
    );
    let matches = tools
        .invoke(&find(json!({"pattern":".txt"})))
        .await
        .outcome
        .unwrap();
    assert_eq!(
        matches,
        json!({"matches":[{"path":"d/bill.txt","kind":"file"}],"truncated":false})
    );
    for path in ["../", "/", "outside"] {
        assert!(
            tools
                .invoke(&find(json!({"path":path})))
                .await
                .outcome
                .is_err()
        );
    }
    granted.store(false, Ordering::Relaxed);
    assert_eq!(
        tools.invoke(&find(json!({}))).await.outcome,
        Err(ToolError::Denied)
    );
}

#[tokio::test]
async fn keyword_search_carries_split_bytes_and_returns_no_body() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("d")).unwrap();
    fs::write(
        root.join("d/one.log"),
        format!("{}应计机密正文", "x".repeat(4095)),
    )
    .unwrap();
    fs::write(root.join("d/other.txt"), "应计").unwrap();
    let query = find(json!({"path":"d","pattern":".log","content":"应计"}));
    let readable = AtomicBool::new(true);
    let policy = |n: &str| n == "find" || readable.load(Ordering::Relaxed);
    let tools = Registry::new(root, &policy).unwrap();
    let result = tools.invoke(&query).await.outcome.unwrap();
    assert_eq!(
        result,
        json!({"truncated":false,"matches":[{"kind":"file","path":"d/one.log","offset":4095}]})
    );
    assert_eq!(tools.reads(), 0);
    readable.store(false, Ordering::Relaxed);
    assert_eq!(tools.invoke(&query).await.outcome, Err(ToolError::Denied));
    let names = Registry::new(root, &policy).unwrap();
    readable.store(true, Ordering::Relaxed);
    assert_eq!(names.invoke(&query).await.outcome, Err(ToolError::Denied));
    let positional = find(json!(["d", ".log", "应计", 1]));
    assert_eq!(
        names.invoke(&positional).await.outcome,
        Err(ToolError::InvalidArguments)
    );
}

#[tokio::test]
async fn keyword_search_stops_at_total_byte_budget() {
    let tmp = tempfile::tempdir().unwrap();
    let tools = Registry::new(tmp.path(), &|_| true).unwrap();
    let file = fs::File::create(tmp.path().join("big")).unwrap();
    file.set_len(2 << 20).unwrap();
    let scan = tools
        .invoke(&find(json!({"content":"absent"})))
        .await
        .outcome
        .unwrap();
    assert_eq!(scan, json!({"truncated":true,"matches":[]}));
    for query in [json!({"content":""}), json!({"content":"x".repeat(129)})] {
        assert_eq!(
            tools.invoke(&find(query)).await.outcome,
            Err(ToolError::InvalidArguments)
        );
    }
}

#[tokio::test]
async fn find_bounds_scan_results_and_accepts_only_known_arguments() {
    let tmp = tempfile::tempdir().unwrap();
    let tools = Registry::new(tmp.path(), &|_| true).unwrap();
    for n in 0..260 {
        fs::write(tmp.path().join(n.to_string()), "x").unwrap();
    }
    let one = tools
        .invoke(&find(json!({"limit":1})))
        .await
        .outcome
        .unwrap();
    assert_eq!(one["matches"].as_array().unwrap().len(), 1);
    assert_eq!(one["truncated"], true);
    let scan = tools
        .invoke(&find(json!({"pattern":"missing"})))
        .await
        .outcome
        .unwrap();
    assert_eq!(scan, json!({"matches":[],"truncated":true}));
    for args in [
        json!({"limit":0}),
        json!({"limit":17}),
        json!({"pattern":""}),
        json!({"extra":true}),
    ] {
        assert_eq!(
            tools.invoke(&find(args)).await.outcome,
            Err(ToolError::InvalidArguments)
        );
    }
    assert_eq!(tools.reads(), 0);
}
