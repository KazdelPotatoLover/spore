//! 受限工作区文本写入：默认原子覆盖，支持追加；严禁符号链接或越界路径。
use super::super::{ToolDefinition, ToolError, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use tempfile::NamedTempFile;

const MAX_WRITE_BYTES: usize = 64 * 1024;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

pub(crate) static SPEC: LazyLock<ToolSpec> = LazyLock::new(|| {
    ToolSpec::new(ToolDefinition {
        name: "write_text",
        description: "在任务工作目录内写入 UTF-8 文本文件（path 必须为工作区内的相对路径，禁止以 / 开头）。默认覆盖，设置 append=true 可分段追加；单次上限 64 KiB。",
        parameters: json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "minLength": 1, "maxLength": 256},
                "content": {"type": "string"},
                "append": {"type": "boolean"}
            },
            "required": ["path", "content"],
            "additionalProperties": false
        }),
    })
});

pub(crate) static EDIT_SPEC: LazyLock<ToolSpec> = LazyLock::new(|| {
    ToolSpec::new(ToolDefinition {
        name: "edit_text",
        description: "对任务工作目录内已有的 UTF-8 文本文件执行精确片段替换（path 必须为相对路径，禁止 / 开头）。修改现有脚本或笔记时优先使用本工具，避免整文件重写。",
        parameters: json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "minLength": 1, "maxLength": 256},
                "old_text": {"type": "string", "minLength": 1},
                "new_text": {"type": "string"},
                "replace_all": {"type": "boolean"}
            },
            "required": ["path", "old_text", "new_text"],
            "additionalProperties": false
        }),
    })
});

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WriteText {
    path: PathBuf,
    content: String,
    #[serde(default)]
    append: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditText {
    path: PathBuf,
    old_text: String,
    new_text: String,
    #[serde(default)]
    replace_all: bool,
}

fn ensure_safe_target(root: &Path, relative: &Path) -> Result<(PathBuf, String), ToolError> {
    if relative.as_os_str().is_empty() || relative.is_absolute() {
        return Err(ToolError::Denied);
    }
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(p) => parts.push(p),
            Component::CurDir => {}
            _ => return Err(ToolError::Denied),
        }
    }
    if parts.is_empty() {
        return Err(ToolError::Denied);
    }
    let mut current = root.to_path_buf();
    for dir in &parts[..parts.len() - 1] {
        current.push(dir);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(ToolError::Denied);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|_| ToolError::Io)?;
            }
            Err(_) => return Err(ToolError::Io),
        }
        let canon = current.canonicalize().map_err(|_| ToolError::Io)?;
        if !canon.starts_with(root) {
            return Err(ToolError::Denied);
        }
    }
    let file_name = parts.last().expect("非空路径");
    current.push(file_name);
    if let Ok(meta) = fs::symlink_metadata(&current)
        && (meta.file_type().is_symlink() || meta.is_dir())
    {
        return Err(ToolError::Denied);
    }
    let normalized = parts
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    Ok((current, normalized))
}

pub(crate) fn write(root: &Path, args: WriteText) -> Result<Value, ToolError> {
    if args.content.len() > MAX_WRITE_BYTES {
        return Err(ToolError::InvalidArguments);
    }
    let (target, normalized) = ensure_safe_target(root, &args.path)?;
    let bytes = args.content.as_bytes();
    let total_bytes = if args.append {
        let existing = match fs::symlink_metadata(&target) {
            Ok(meta) => meta.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(_) => return Err(ToolError::Io),
        };
        let next = existing
            .checked_add(bytes.len() as u64)
            .ok_or(ToolError::OutputLimit)?;
        if next > MAX_FILE_BYTES {
            return Err(ToolError::OutputLimit);
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&target)
            .map_err(|_| ToolError::Io)?;
        file.write_all(bytes).map_err(|_| ToolError::Io)?;
        file.sync_all().map_err(|_| ToolError::Io)?;
        next
    } else {
        let parent = target.parent().ok_or(ToolError::Io)?;
        let mut tmp = NamedTempFile::new_in(parent).map_err(|_| ToolError::Io)?;
        tmp.write_all(bytes).map_err(|_| ToolError::Io)?;
        tmp.as_file().sync_all().map_err(|_| ToolError::Io)?;
        tmp.persist(&target).map_err(|_| ToolError::Io)?;
        bytes.len() as u64
    };
    Ok(json!({
        "path": normalized,
        "bytes_written": bytes.len(),
        "total_bytes": total_bytes,
    }))
}

pub(crate) fn edit(root: &Path, args: EditText) -> Result<Value, ToolError> {
    if args.old_text.is_empty()
        || args.old_text.len() > MAX_WRITE_BYTES
        || args.new_text.len() > MAX_WRITE_BYTES
    {
        return Err(ToolError::InvalidArguments);
    }
    let (target, normalized) = ensure_safe_target(root, &args.path)?;
    let meta = fs::symlink_metadata(&target).map_err(|_| ToolError::Io)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(ToolError::Denied);
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(ToolError::OutputLimit);
    }
    let existing = fs::read_to_string(&target).map_err(|_| ToolError::Io)?;
    let matches = existing.matches(&args.old_text).count();
    if matches == 0 {
        return Ok(json!({
            "edited": false,
            "path": normalized,
            "matches": 0,
            "error": "未找到匹配的 old_text，请先用 read_text 确认文件当前内容",
        }));
    }
    if matches > 1 && !args.replace_all {
        return Ok(json!({
            "edited": false,
            "path": normalized,
            "matches": matches,
            "error": "old_text 在文件中出现多次，请提供更多上下文使其唯一，或设置 replace_all=true",
        }));
    }
    let updated = if args.replace_all {
        existing.replace(&args.old_text, &args.new_text)
    } else {
        existing.replacen(&args.old_text, &args.new_text, 1)
    };
    if updated.len() as u64 > MAX_FILE_BYTES {
        return Err(ToolError::OutputLimit);
    }
    let parent = target.parent().ok_or(ToolError::Io)?;
    let mut tmp = NamedTempFile::new_in(parent).map_err(|_| ToolError::Io)?;
    tmp.write_all(updated.as_bytes())
        .map_err(|_| ToolError::Io)?;
    tmp.as_file().sync_all().map_err(|_| ToolError::Io)?;
    tmp.persist(&target).map_err(|_| ToolError::Io)?;
    Ok(json!({
        "edited": true,
        "path": normalized,
        "replacements": if args.replace_all { matches } else { 1 },
        "total_bytes": updated.len(),
    }))
}
