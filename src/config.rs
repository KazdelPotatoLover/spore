use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::agent::Task;
use crate::llm::{FakeModel, Turn};
use crate::tool::{FixtureTools, Tools};

const MAX_FIXTURE_BYTES: u64 = 64 * 1024;

/// 单题和模拟赛配置使用相同的 4 KiB 文本上限，夹具另有独立上限。
pub fn read_config(path: &Path) -> Result<String, &'static str> {
    let mut text = String::new();
    File::open(path)
        .map_err(|_| "无法打开配置")?
        .take(4097)
        .read_to_string(&mut text)
        .map_err(|_| "无法读取配置")?;
    if text.len() > 4096 {
        return Err("配置超过 4 KiB");
    }
    Ok(text)
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Single,
    Multi,
}

#[derive(Deserialize)]
pub struct Provider {
    pub quota_group: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Models {
    pub mode: Mode,
    pub default: String,
    pub allowed: Vec<String>,
    #[serde(default)]
    pub stages: BTreeMap<String, String>,
    pub providers: BTreeMap<String, Provider>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fixture {
    pub case: String,
    pub task: Task,
    pub model_turns: Vec<Turn>,
    pub expected: Expected,
}

#[derive(Deserialize)]
pub struct Expected {
    pub tool_result: Value,
    pub answer: String,
    pub model_calls: usize,
    pub tool_calls: usize,
}

impl Fixture {
    pub fn read(input: impl Read) -> Result<Self, &'static str> {
        let mut bytes = Vec::new();
        input
            .take(MAX_FIXTURE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "夹具读取失败")?;
        if bytes.len() as u64 > MAX_FIXTURE_BYTES {
            return Err("夹具超过 64 KiB");
        }
        serde_json::from_slice(&bytes).map_err(|_| "夹具格式错误")
    }

    pub fn model<'a>(&'a self, allowed: &'a FixtureTools) -> FakeModel<'a> {
        FakeModel::new(
            &self.task.goal,
            allowed.definitions(),
            &self.model_turns,
            Ok(self.expected.tool_result.clone()),
        )
    }
}

#[test]
fn oversized_input_stops_before_parsing() {
    assert_eq!(
        Fixture::read(std::io::repeat(b' ')).err(),
        Some("夹具超过 64 KiB")
    );
}
