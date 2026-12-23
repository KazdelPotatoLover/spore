//! 将 ADR-004 技能包（L0 发现 / L1 激活 / L2 资源读取）桥接为 Agent 原生只读工具。
use super::loader::Skill;
use crate::tool::{ToolCall, ToolDefinition, ToolError, ToolResult, ToolSpec, Tools};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::{Arc, LazyLock};

const PAGE_LIMIT: usize = 3072;

/// 跨任务共享的只读技能目录索引，进程启动时扫描一次。
pub struct SkillCatalog {
    skills: BTreeMap<String, Skill>,
}

impl SkillCatalog {
    pub fn load(dir: &Path) -> io::Result<Self> {
        let mut skills = BTreeMap::new();
        if !dir.exists() {
            return Ok(Self { skills });
        }
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() && path.join("SKILL.md").is_file() {
                let skill = Skill::discover(&path)?;
                skills.insert(skill.name.clone(), skill);
            }
        }
        Ok(Self { skills })
    }

    pub fn len(&self) -> usize {
        self.skills.len()
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }

    pub fn names(&self) -> Vec<&str> {
        self.skills.keys().map(String::as_str).collect()
    }

    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.get(name)
    }

    pub fn summary(&self) -> Vec<(&str, &str)> {
        self.skills
            .values()
            .map(|s| (s.name.as_str(), s.description.as_str()))
            .collect()
    }
}

static SPECS: LazyLock<[ToolSpec; 3]> = LazyLock::new(|| {
    [
        ToolSpec::new(ToolDefinition {
            name: "skill_list",
            description: "列出当前可用技能包的名称与简介（L0 发现，不加载正文）。",
            parameters: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        }),
        ToolSpec::new(ToolDefinition {
            name: "skill_activate",
            description: "按名称激活技能包并分页读取其 SKILL.md 指导正文（L1 激活）。",
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "minLength": 1, "maxLength": 64},
                    "offset": {"type": "integer", "minimum": 0},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 3072}
                },
                "required": ["name"],
                "additionalProperties": false
            }),
        }),
        ToolSpec::new(ToolDefinition {
            name: "skill_resource",
            description: "分页读取指定技能包内 references/assets/scripts 下的参考文本（L2 只读，不执行脚本）。",
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "minLength": 1, "maxLength": 64},
                    "path": {"type": "string", "minLength": 1, "maxLength": 256},
                    "offset": {"type": "integer", "minimum": 0},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 3072}
                },
                "required": ["name", "path"],
                "additionalProperties": false
            }),
        }),
    ]
});

/// 每个任务持有轻量的 `SkillTools`，共享同一份 `Arc<SkillCatalog>`。
pub struct SkillTools {
    catalog: Arc<SkillCatalog>,
    granted: Vec<String>,
}

impl SkillTools {
    pub fn new(catalog: Arc<SkillCatalog>, granted: Vec<String>) -> Self {
        Self { catalog, granted }
    }

    fn dispatch(&self, call: &ToolCall) -> Result<Value, ToolError> {
        if !call.arguments.is_object() {
            return Err(ToolError::InvalidArguments);
        }
        match call.name.as_str() {
            "skill_list" => {
                if !call
                    .arguments
                    .as_object()
                    .is_some_and(serde_json::Map::is_empty)
                {
                    return Err(ToolError::InvalidArguments);
                }
                let items: Vec<Value> = self
                    .catalog
                    .summary()
                    .into_iter()
                    .map(|(name, description)| json!({"name": name, "description": description}))
                    .collect();
                Ok(json!({"skills": items}))
            }
            "skill_activate" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    name: String,
                    #[serde(default)]
                    offset: usize,
                    #[serde(default = "default_limit")]
                    limit: usize,
                }
                let args: Args = serde_json::from_value(call.arguments.clone())
                    .map_err(|_| ToolError::InvalidArguments)?;
                let skill = self
                    .catalog
                    .get(&args.name)
                    .ok_or(ToolError::InvalidArguments)?;
                let granted: Vec<&str> = self.granted.iter().map(String::as_str).collect();
                let active = skill.activate(&granted).map_err(|_| ToolError::Io)?;
                let page = slice_utf8(&active.instructions, args.offset, args.limit)?;
                Ok(json!({
                    "name": active.skill.name,
                    "instructions": page.text,
                    "truncated": page.truncated,
                    "next_offset": page.next_offset,
                }))
            }
            "skill_resource" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    name: String,
                    path: String,
                    #[serde(default)]
                    offset: usize,
                    #[serde(default = "default_limit")]
                    limit: usize,
                }
                let args: Args = serde_json::from_value(call.arguments.clone())
                    .map_err(|_| ToolError::InvalidArguments)?;
                let skill = self
                    .catalog
                    .get(&args.name)
                    .ok_or(ToolError::InvalidArguments)?;
                let granted: Vec<&str> = self.granted.iter().map(String::as_str).collect();
                let active = skill.activate(&granted).map_err(|_| ToolError::Io)?;
                let bytes = active.resource(&args.path).map_err(|_| ToolError::Denied)?;
                let content = String::from_utf8(bytes).map_err(|_| ToolError::InvalidArguments)?;
                let page = slice_utf8(&content, args.offset, args.limit)?;
                Ok(json!({
                    "name": active.skill.name,
                    "path": args.path,
                    "text": page.text,
                    "truncated": page.truncated,
                    "next_offset": page.next_offset,
                }))
            }
            _ => Err(ToolError::UnknownTool),
        }
    }
}

fn default_limit() -> usize {
    PAGE_LIMIT
}

struct Page<'a> {
    text: &'a str,
    truncated: bool,
    next_offset: Option<usize>,
}

fn slice_utf8(text: &str, offset: usize, limit: usize) -> Result<Page<'_>, ToolError> {
    if !(1..=PAGE_LIMIT).contains(&limit) || offset > text.len() || !text.is_char_boundary(offset) {
        return Err(ToolError::InvalidArguments);
    }
    let tail = &text[offset..];
    if tail.len() <= limit {
        return Ok(Page {
            text: tail,
            truncated: false,
            next_offset: None,
        });
    }
    let end = tail.floor_char_boundary(limit);
    if end == 0 {
        return Err(ToolError::InvalidArguments);
    }
    Ok(Page {
        text: &tail[..end],
        truncated: true,
        next_offset: Some(offset + end),
    })
}

impl Tools for SkillTools {
    fn definitions(&self) -> &[ToolSpec] {
        &*SPECS
    }

    fn independent(&self, _call: &ToolCall) -> bool {
        true
    }

    async fn invoke(&self, call: &ToolCall) -> ToolResult {
        ToolResult {
            call_id: call.id.clone(),
            outcome: self.dispatch(call),
        }
    }
}
