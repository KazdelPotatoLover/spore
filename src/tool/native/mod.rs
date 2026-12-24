mod find;
pub(crate) mod write;
pub(super) use find::Find;

use super::{ToolDefinition, ToolError, ToolSpec};
use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

pub(super) const DEFAULT_PAGE_SIZE: usize = 1024;
pub(super) const MAX_PAGE_SIZE: usize = 16 * 1024;

pub(super) fn read_spec(max_bytes: usize) -> ToolSpec {
    let limit = max_bytes.clamp(1, MAX_PAGE_SIZE);
    if limit == DEFAULT_PAGE_SIZE {
        return CATALOG[0].clone();
    }
    ToolSpec::new(ToolDefinition {
        name: "read_text",
        description: "读取任务目录内 UTF-8 文本（path 必须为工作区内的相对路径，禁止以 / 开头）。offset 为字节偏移，默认 0；省略 limit 时读取参数定义允许的最大字节数（最高 16384 字节），截断时用 next_offset 续读。",
        parameters: json!({
            "type":"object","properties":{
                "path":{"type":"string"},"offset":{"type":"integer","minimum":0},
                "limit":{"type":"integer","minimum":1,"maximum":limit}
            },"required":["path"],"additionalProperties":false
        }),
    })
}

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

// 项目为交互授权的资料目录。列表、正文检索和直接读取使用同一份排除规则。
fn private(path: &Path) -> bool {
    path.components().any(|part| {
        let Component::Normal(name) = part else {
            return false;
        };
        let name = name.to_string_lossy().to_ascii_lowercase();
        name.starts_with('.')
            || matches!(
                name.as_str(),
                "id_rsa"
                    | "id_ed25519"
                    | "credentials"
                    | "credentials.json"
                    | "secrets.json"
                    | "workbench.sqlite3"
            )
            || [".key", ".pem", ".p12", ".pfx"]
                .iter()
                .any(|s| name.ends_with(s))
    })
}
fn resolve(root: &Path, path: &Path, project: bool) -> Result<PathBuf, ToolError> {
    if path
        .components()
        .any(|p| !matches!(p, Component::Normal(_) | Component::CurDir))
    {
        return Err(ToolError::Denied);
    }
    let file = root.join(path).canonicalize().map_err(|_| ToolError::Io)?;
    if !file.starts_with(root)
        || (project && (private(path) || private(file.strip_prefix(root).unwrap())))
    {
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
    #[serde(default)]
    limit: Option<usize>,
}

pub(super) fn read(
    root: &Path,
    args: ReadText,
    project: bool,
    max_page: usize,
) -> Result<Value, ToolError> {
    let limit = args.limit.unwrap_or(max_page);
    if !(1..=max_page).contains(&limit) || args.offset > i64::MAX as u64 {
        return Err(ToolError::InvalidArguments);
    }
    let path = resolve(root, &args.path, project)?;
    if !path.is_file() {
        return Err(ToolError::Denied);
    }
    let mut file = std::fs::File::open(path).map_err(|_| ToolError::Io)?;
    if args.offset != 0 {
        file.seek(SeekFrom::Start(args.offset))
            .map_err(|_| ToolError::Io)?;
    }
    let mut buf = Vec::with_capacity(limit + 1);
    file.take(limit as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|_| ToolError::Io)?;
    let truncated = buf.len() > limit;
    buf.truncate(limit);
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

#[cfg(all(test, feature = "console"))]
#[test]
fn project_filters_direct_and_recursive_access() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("notes")).unwrap();
    for file in [
        "notes/.env.local",
        "notes/key.pem",
        "notes/credentials.json",
    ] {
        std::fs::write(root.join(file), "fixture").unwrap();
        assert!(resolve(&root, Path::new(file), true).is_err());
    }
    std::fs::write(root.join("notes/a.txt"), "fixture").unwrap();
    let search: Find = serde_json::from_value(json!({"content":"fixture"})).unwrap();
    let result = search.run(&root, true).unwrap();
    assert_eq!(result["matches"].as_array().unwrap().len(), 1);
    assert_eq!(result["matches"][0]["path"], "notes/a.txt");
}
