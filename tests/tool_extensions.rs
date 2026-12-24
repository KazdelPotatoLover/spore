//! 验证受限写入、受控命令执行与产物落盘、工具组合器以及技能工具桥接。
use serde_json::json;
use spore::skill::tools::{SkillCatalog, SkillTools};
#[cfg(unix)]
use spore::tool::exec::ExecPolicy;
use spore::tool::registry::Registry;
use spore::tool::{Composite, ToolCall, ToolError, Tools};
use std::fs;
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
#[tokio::test]
async fn write_text_and_exec_spillover_preserve_boundaries_and_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::with_allowed_list(
        dir.path(),
        ["read_text", "find", "write_text", "exec"]
            .into_iter()
            .map(String::from),
    )
    .unwrap();
    reg.enable_write().unwrap();
    let policy = ExecPolicy {
        preview_bytes: 256,
        max_capture_bytes: 32 * 1024,
        default_timeout: Duration::from_secs(5),
        max_timeout: Duration::from_secs(10),
        ..ExecPolicy::default()
    };
    reg.enable_exec(policy).unwrap();

    // write_text 拒绝越界路径
    let escape = reg
        .invoke(&ToolCall {
            id: "w0".into(),
            name: "write_text".into(),
            arguments: json!({"path": "../evil.txt", "content": "nope"}),
        })
        .await;
    assert_eq!(escape.outcome, Err(ToolError::Denied));

    // write_text 正常写入 + 追加
    let w1 = reg
        .invoke(&ToolCall {
            id: "w1".into(),
            name: "write_text".into(),
            arguments: json!({"path": "scripts/gen.sh", "content": "i=0\nwhile [ $i -lt 40 ]; do\n"}),
        })
        .await;
    assert!(w1.outcome.is_ok());
    let w2 = reg
        .invoke(&ToolCall {
            id: "w2".into(),
            name: "write_text".into(),
            arguments: json!({
                "path": "scripts/gen.sh",
                "content": "echo \"line-$i-payload-marker-0123456789\"\ni=$((i+1))\ndone\n",
                "append": true
            }),
        })
        .await;
    assert!(w2.outcome.is_ok());

    // exec 执行大输出命令，验证自动落盘到 .spore_outputs/，且截断预览同时保留头尾，并可通过 read_text 回查
    let exec_res = reg
        .invoke(&ToolCall {
            id: "e1".into(),
            name: "exec".into(),
            arguments: json!({"command": "sh scripts/gen.sh"}),
        })
        .await
        .outcome
        .unwrap();
    assert_eq!(exec_res["exit_code"], 0);
    assert_eq!(exec_res["truncated"], true);
    assert_eq!(exec_res["saved"], true);
    let preview = exec_res["stdout"].as_str().unwrap();
    assert!(preview.contains("line-0-payload"));
    assert!(preview.contains("line-39-payload"));
    let saved_path = exec_res["stdout_path"].as_str().unwrap();
    assert!(saved_path.starts_with(".spore_outputs/"));

    let found = reg
        .invoke(&ToolCall {
            id: "f1".into(),
            name: "find".into(),
            arguments: json!({"path": ".spore_outputs", "content": "line-39-payload"}),
        })
        .await
        .outcome
        .unwrap();
    let offset = found["matches"][0]["offset"].as_u64().unwrap();
    let tail = reg
        .invoke(&ToolCall {
            id: "r1".into(),
            name: "read_text".into(),
            arguments: json!({"path": saved_path, "offset": offset, "limit": 64}),
        })
        .await
        .outcome
        .unwrap();
    assert!(tail["text"].as_str().unwrap().contains("line-39-payload"));

    // 验证宿主密钥不会泄漏到 exec 子进程环境
    let env_check = reg
        .invoke(&ToolCall {
            id: "e2".into(),
            name: "exec".into(),
            arguments: json!({"command": "printf '%s' \"$SPORE_API_KEY\""}),
        })
        .await
        .outcome
        .unwrap();
    assert_eq!(env_check["stdout"], "");

    // 验证超时回收进程组并归还信号量许可
    let permits = Arc::new(tokio::sync::Semaphore::new(1));
    let slot = permits.clone().acquire_owned().await.unwrap();
    let timed_out = reg
        .invoke_permitted(
            &ToolCall {
                id: "e3".into(),
                name: "exec".into(),
                arguments: json!({"command": "sleep 5", "timeout_sec": 1}),
            },
            slot,
        )
        .await;
    assert_eq!(timed_out.outcome, Err(ToolError::Timeout));
    assert_eq!(permits.available_permits(), 1);

    // 验证开启 return_partial_on_timeout 后，超时会返回已产生的 stdout/stderr 并附带 timed_out=true
    let mut partial_reg = Registry::with_allowed_list(dir.path(), ["exec".into()]).unwrap();
    partial_reg
        .enable_exec(ExecPolicy {
            return_partial_on_timeout: true,
            ..ExecPolicy::default()
        })
        .unwrap();
    let slot2 = permits.clone().acquire_owned().await.unwrap();
    let partial = partial_reg
        .invoke_permitted(
            &ToolCall {
                id: "e3b".into(),
                name: "exec".into(),
                arguments: json!({"command": "printf 'partial-progress\\n'; sleep 5", "timeout_sec": 1}),
            },
            slot2,
        )
        .await
        .outcome
        .unwrap();
    assert_eq!(partial["timed_out"], true);
    assert!(partial["exit_code"].is_null());
    assert!(
        partial["stdout"]
            .as_str()
            .unwrap()
            .contains("partial-progress")
    );
    assert_eq!(permits.available_permits(), 1);

    // 验证可配置 read_text 4 KiB 单页读取上限
    reg.set_read_page_limit(4096);
    fs::write(dir.path().join("big.txt"), "x".repeat(5000)).unwrap();
    let page = reg
        .invoke(&ToolCall {
            id: "r4k".into(),
            name: "read_text".into(),
            arguments: json!({"path": "big.txt"}),
        })
        .await
        .outcome
        .unwrap();
    assert_eq!(page["text"].as_str().unwrap().len(), 4096);
    assert_eq!(page["truncated"], true);
    let too_big = reg
        .invoke(&ToolCall {
            id: "r4k2".into(),
            name: "read_text".into(),
            arguments: json!({"path": "big.txt", "limit": 4097}),
        })
        .await;
    assert_eq!(too_big.outcome, Err(ToolError::InvalidArguments));

    // 验证 16 KiB 单页上限与 edit_text 精确局部替换
    let mut edit_reg = Registry::with_allowed_list(
        dir.path(),
        ["read_text", "write_text", "edit_text"]
            .into_iter()
            .map(String::from),
    )
    .unwrap();
    edit_reg.set_read_page_limit(16 * 1024);
    edit_reg.enable_write().unwrap();
    fs::write(dir.path().join("big16k.txt"), "y".repeat(20_000)).unwrap();
    let page16 = edit_reg
        .invoke(&ToolCall {
            id: "r16k".into(),
            name: "read_text".into(),
            arguments: json!({"path": "big16k.txt"}),
        })
        .await
        .outcome
        .unwrap();
    assert_eq!(page16["text"].as_str().unwrap().len(), 16 * 1024);
    assert_eq!(page16["truncated"], true);

    fs::write(dir.path().join("solve.py"), "x = 1\ny = 1\nz = 2\n").unwrap();
    let ambiguous = edit_reg
        .invoke(&ToolCall {
            id: "ed1".into(),
            name: "edit_text".into(),
            arguments: json!({"path": "solve.py", "old_text": "= 1", "new_text": "= 9"}),
        })
        .await
        .outcome
        .unwrap();
    assert_eq!(ambiguous["edited"], false);
    assert_eq!(ambiguous["matches"], 2);

    let patched = edit_reg
        .invoke(&ToolCall {
            id: "ed2".into(),
            name: "edit_text".into(),
            arguments: json!({"path": "solve.py", "old_text": "y = 1", "new_text": "y = 42"}),
        })
        .await
        .outcome
        .unwrap();
    assert_eq!(patched["edited"], true);
    assert_eq!(patched["replacements"], 1);
    assert_eq!(
        fs::read_to_string(dir.path().join("solve.py")).unwrap(),
        "x = 1\ny = 42\nz = 2\n"
    );
}

#[tokio::test]
async fn skill_tools_compose_with_registry_and_serve_progressive_loading() {
    let root = tempfile::tempdir().unwrap();
    let skill_dir = root.path().join("skills/demo-guide");
    fs::create_dir_all(skill_dir.join("references")).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: demo-guide\ndescription: 通用检查流程\n---\n第一步先核对输入。\n",
    )
    .unwrap();
    fs::write(
        skill_dir.join("references/checklist.txt"),
        "检查项A\n检查项B\n",
    )
    .unwrap();

    let catalog = Arc::new(SkillCatalog::load(&root.path().join("skills")).unwrap());
    assert_eq!(catalog.len(), 1);
    let ws = root.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let reg = Registry::with_allowed_list(&ws, ["read_text".into()]).unwrap();
    let skills = SkillTools::new(catalog, vec!["read_text".into()]);
    let combined = Composite::new(reg, skills).unwrap();

    let listed = combined
        .invoke(&ToolCall {
            id: "s1".into(),
            name: "skill_list".into(),
            arguments: json!({}),
        })
        .await
        .outcome
        .unwrap();
    assert_eq!(listed["skills"][0]["name"], "demo-guide");

    let active = combined
        .invoke(&ToolCall {
            id: "s2".into(),
            name: "skill_activate".into(),
            arguments: json!({"name": "demo-guide"}),
        })
        .await
        .outcome
        .unwrap();
    assert!(
        active["instructions"]
            .as_str()
            .unwrap()
            .contains("第一步先核对输入")
    );

    let res = combined
        .invoke(&ToolCall {
            id: "s3".into(),
            name: "skill_resource".into(),
            arguments: json!({"name": "demo-guide", "path": "references/checklist.txt"}),
        })
        .await
        .outcome
        .unwrap();
    assert!(res["text"].as_str().unwrap().contains("检查项B"));
}
