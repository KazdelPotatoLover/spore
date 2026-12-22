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
#[cfg(unix)]
mod trusted_scripts {
    use super::*;
    use spore::tool::script::Script;
    use std::time::Duration;

    fn call() -> ToolCall {
        ToolCall {
            id: "s1".into(),
            name: "check".into(),
            arguments: json!({"input":"one two"}),
        }
    }

    fn registered(dir: &std::path::Path, body: &str, timeout: Duration) -> Registry<'static> {
        let path = dir.join("check.sh");
        fs::write(&path, body).unwrap();
        let mut registry = Registry::new(dir, &|_| true).unwrap();
        registry
            .register(
                "check",
                Script {
                    interpreter: "/bin/sh".into(),
                    path,
                    timeout,
                },
            )
            .unwrap();
        registry
    }

    #[tokio::test]
    async fn missing_interpreter_does_not_disable_native_tools() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("data"), "ok").unwrap();
        let mut tools = Registry::new(dir.path(), &|_| true).unwrap();
        let missing = Script {
            interpreter: dir.path().join("missing"),
            path: dir.path().join("data"),
            timeout: Duration::from_secs(1),
        };
        tools.register("check", missing).unwrap();
        assert_eq!(
            tools.invoke(&call()).await.outcome,
            Err(ToolError::Dependency)
        );
        assert_eq!(
            tools.invoke(&read("data")).await.outcome.unwrap()["text"],
            "ok"
        );
    }

    #[tokio::test]
    async fn both_pipes_are_drained_and_preview_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let tools = registered(
            dir.path(),
            r#"printf '%s:%s' "$#" "$1"
            /usr/bin/head -c 160000 /dev/zero >&2
            /usr/bin/head -c 160000 /dev/zero"#,
            Duration::from_secs(3),
        );
        let output = tools.invoke(&call()).await.outcome.unwrap();
        assert!(output["stdout"].as_str().unwrap().starts_with("1:one two"));
        assert!(output.to_string().len() <= 8192);
        assert_eq!(output["truncated"], true);
        assert_eq!(output["saved"], false);
    }

    #[tokio::test]
    async fn timeout_reaps_child_before_returning() {
        let dir = tempfile::tempdir().unwrap();
        let tools = registered(
            dir.path(),
            "echo $$ > pid\nexec /bin/sleep 10",
            Duration::from_millis(150),
        );
        assert_eq!(tools.invoke(&call()).await.outcome, Err(ToolError::Timeout));
        let pid = fs::read_to_string(dir.path().join("pid")).unwrap();
        assert!(!std::path::Path::new("/proc").join(pid.trim()).exists());
    }
}
#[cfg(target_os = "linux")]
#[tokio::test]
async fn dropping_caller_holds_permit_until_child_is_reaped() {
    use std::{sync::Arc, time::Duration};
    use tokio::{
        sync::Semaphore,
        time::{sleep, timeout},
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wait.sh");
    fs::write(&path, "trap '' TERM\necho $$ > pid\nexec /bin/sleep 10").unwrap();
    let mut registry = Registry::new(dir.path(), &|_| true).unwrap();
    registry
        .register(
            "wait",
            spore::tool::script::Script {
                interpreter: "/bin/sh".into(),
                path,
                timeout: Duration::from_secs(5),
            },
        )
        .unwrap();
    let slots = Arc::new(Semaphore::new(1));
    let permit = slots.clone().acquire_owned().await.unwrap();
    let request = ToolCall {
        id: "w".into(),
        name: "wait".into(),
        arguments: json!({"input":""}),
    };
    let pidfile = dir.path().join("pid");
    let pid = tokio::select! {
        _=registry.invoke_permitted(&request,permit)=>panic!("脚本意外结束"),
        pid=timeout(Duration::from_secs(2),async {
            loop {
                if let Ok(pid)=fs::read_to_string(&pidfile) && !pid.is_empty() { break pid; }
                sleep(Duration::from_millis(5)).await;
            }
        })=>pid.unwrap(),
    };
    assert_eq!(slots.available_permits(), 0);
    let _returned = timeout(Duration::from_secs(2), slots.acquire())
        .await
        .unwrap()
        .unwrap();
    assert!(!std::path::Path::new("/proc").join(pid.trim()).exists());
}
