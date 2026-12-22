use std::collections::BTreeMap;
use std::io::Read;

use serde::Deserialize;
use serde_json::Value;

use crate::agent::Task;
use crate::llm::{FakeModel, Turn};
use crate::tool::{FixtureTools, Tools};

const MAX_FIXTURE_BYTES: u64 = 64 * 1024;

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
