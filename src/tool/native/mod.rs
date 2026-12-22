use super::{ToolError, ToolSpec};
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Component, Path};

pub fn read_spec() -> ToolSpec {
    ToolSpec {
        name: "read_text",
        description: "读取本任务目录内文本的首 1024 字节",
        parameters: json!({
            "type":"object","properties":{"path":{"type":"string"}},"required":["path"],"additionalProperties":false
        }),
    }
}

pub fn read(root: &Path, path: &Path) -> Result<Value, ToolError> {
    if path
        .components()
        .any(|p| !matches!(p, Component::Normal(_)))
    {
        return Err(ToolError::Denied);
    }
    let file = root.join(path).canonicalize().map_err(|_| ToolError::Io)?;
    if !file.starts_with(root) || !file.is_file() {
        return Err(ToolError::Denied);
    }
    let mut buf = Vec::new();
    std::fs::File::open(file)
        .and_then(|f| f.take(1025).read_to_end(&mut buf))
        .map_err(|_| ToolError::Io)?;
    let truncated = buf.len() > 1024;
    buf.truncate(1024);
    Ok(json!({"text":String::from_utf8_lossy(&buf), "truncated":truncated}))
}
