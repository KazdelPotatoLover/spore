use serde_json::json;
use spore::tool::{ToolCall, ToolError, Tools, registry::Registry};
use std::{
    fs,
    sync::atomic::{AtomicBool, Ordering},
};

fn read(path: &str) -> ToolCall {
    ToolCall {
        id: "r1".into(),
        name: "read_text".into(),
        arguments: json!({"path":path}),
    }
}

#[tokio::test]
async fn native_read_is_bounded_scoped_and_rechecks_permission() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("data"), "a".repeat(60000)).unwrap();
    let granted = AtomicBool::new(true);
    let policy = |name: &str| name == "read_text" && granted.load(Ordering::Relaxed);
    let registry = Registry::new(dir.path(), &policy).unwrap();
    assert_eq!(registry.definitions().len(), 1);
    let response = registry.invoke(&read("data")).await.outcome.unwrap();
    assert_eq!(response["truncated"], true);
    assert_eq!(response["text"].as_str().unwrap().len(), 1024);
    assert!(registry.invoke(&read("../data")).await.outcome.is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../", dir.path().join("outside")).unwrap();
        assert!(registry.invoke(&read("outside")).await.outcome.is_err());
    }
    granted.store(false, Ordering::Relaxed);
    assert_eq!(
        registry.invoke(&read("data")).await.outcome,
        Err(ToolError::Denied)
    );
}
