mod find;
pub(crate) mod write;
pub(super) use find::Find;

use super::{ToolDefinition, ToolError, ToolSpec};
use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

pub(super) static CATALOG: LazyLock<[ToolSpec; 2]> = LazyLock::new(|| {
    [
        ToolSpec::new(ToolDefinition {
            name: "read_text",
            description: "读取任务目录内 UTF-8 文本。offset 为字节偏移，默认 0；最多 1024 字节，截断时用 next_offset 续读。",
            parameters: json!({
                "type":"object","properties":{
                    "path":{"type":"string"},"offset":{"type":"integer","minimum":0},
                    "limit":{"type":"integer","minimum":1,"maximum":1024}
                },"required":["path"],"additionalProperties":false
            }),
        }),
        ToolSpec::new(ToolDefinition {
            name: "find",
            description: "列出目录 path（默认根目录）。按文件名 pattern 或正文 content 子串递归筛选，各限 128 字节。正文需 read_text 权限，返回每个文件首个命中的字节 offset。截断时缩小范围。",
            parameters: json!({
                "type":"object","properties":{
                    "path":{"type":"string"},
                    "pattern":{"type":"string","minLength":1,"maxLength":128},
                    "content":{"type":"string","minLength":1,"maxLength":128},
                    "limit":{"type":"integer","minimum":1,"maximum":16}
                },"additionalProperties":false
            }),
        }),
    ]
});

fn resolve(root: &Path, path: &Path) -> Result<PathBuf, ToolError> {
    if path
        .components()
        .any(|p| !matches!(p, Component::Normal(_) | Component::CurDir))
    {
        return Err(ToolError::Denied);
    }
    let file = root.join(path).canonicalize().map_err(|_| ToolError::Io)?;
    if !file.starts_with(root) {
        return Err(ToolError::Denied);
    }
    Ok(file)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadText {
    path: PathBuf,
    #[serde(default)]
    offset: u64,
    #[serde(default = "page_size")]
    limit: usize,
}

fn page_size() -> usize {
    1024
}

pub(super) fn read(root: &Path, args: ReadText) -> Result<Value, ToolError> {
    if !(1..=page_size()).contains(&args.limit) || args.offset > i64::MAX as u64 {
        return Err(ToolError::InvalidArguments);
    }
    let path = resolve(root, &args.path)?;
    if !path.is_file() {
        return Err(ToolError::Denied);
    }
    let mut file = std::fs::File::open(path).map_err(|_| ToolError::Io)?;
    if args.offset != 0 {
        file.seek(SeekFrom::Start(args.offset))
            .map_err(|_| ToolError::Io)?;
    }
    let mut buf = Vec::with_capacity(args.limit + 1);
    file.take(args.limit as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|_| ToolError::Io)?;
    let truncated = buf.len() > args.limit;
    buf.truncate(args.limit);
    // 分页只回退尾部不完整的字符；页首不对齐或整页放不下一个字符时拒绝，避免原地循环。
    if let Err(e) = std::str::from_utf8(&buf) {
        if !truncated || e.error_len().is_some() || e.valid_up_to() == 0 {
            return Err(ToolError::InvalidArguments);
        }
        buf.truncate(e.valid_up_to());
    }
    let text = String::from_utf8(buf).map_err(|_| ToolError::InvalidArguments)?;
    let mut result = json!({"truncated":truncated});
    if truncated {
        result["next_offset"] = Value::from(args.offset + text.len() as u64);
    }
    result["text"] = Value::String(text);
    Ok(result)
}
