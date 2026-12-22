use serde::Deserialize;
use serde_json::Value;

use crate::tool::{ToolCall, ToolError, ToolResult, ToolSpec};

/// 单题夹具每轮最多一次工具调用，不能静默丢弃额外调用。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Turn {
    ToolCalls { calls: [ToolCall; 1] },
    Final { text: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Exchange {
    pub call: ToolCall,
    pub result: ToolResult,
}

#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub goal: &'a str,
    pub tools: &'a [ToolSpec],
    pub previous: Option<&'a Exchange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelError {
    InvalidRequest,
    InvalidFeedback,
    ScriptExhausted,
}

pub trait Model {
    fn respond(&mut self, request: Request<'_>) -> Result<Turn, ModelError>;
}

/// 借用离线脚本，只有通过协议校验才能取走下一轮响应。
pub struct FakeModel<'a> {
    goal: &'a str,
    tools: &'a [ToolSpec],
    turns: &'a [Turn],
    expected_result: Result<Value, ToolError>,
    sent: usize,
}

impl<'a> FakeModel<'a> {
    pub fn new(
        goal: &'a str,
        tools: &'a [ToolSpec],
        turns: &'a [Turn],
        expected_result: Result<Value, ToolError>,
    ) -> Self {
        Self {
            goal,
            tools,
            turns,
            expected_result,
            sent: 0,
        }
    }

    pub fn turns_sent(&self) -> usize {
        self.sent
    }
}

impl Model for FakeModel<'_> {
    fn respond(&mut self, request: Request<'_>) -> Result<Turn, ModelError> {
        if request.goal.is_empty() || request.goal != self.goal || request.tools != self.tools {
            return Err(ModelError::InvalidRequest);
        }
        let next = self
            .turns
            .get(self.sent)
            .ok_or(ModelError::ScriptExhausted)?;
        match (self.turns[..self.sent].last(), request.previous) {
            (None, None) => {}
            (Some(Turn::ToolCalls { calls: [original] }), Some(Exchange { call, result }))
                if call == original
                    && result.call_id == original.id
                    && result.outcome == self.expected_result => {}
            _ => return Err(ModelError::InvalidFeedback),
        }
        self.sent += 1;
        Ok(next.clone())
    }
}
