use serde::Deserialize;
use serde_json::Value;

pub use crate::error::ModelError;
use crate::tool::{ToolCall, ToolError, ToolResult, ToolSpec};
pub mod gateway;
mod limiter;
pub mod openai;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Turn {
    ToolCalls { calls: Vec<ToolCall> },
    Final { text: String },
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Exchange {
    pub call: ToolCall,
    pub result: ToolResult,
}

#[derive(Clone, Copy, serde::Serialize)]
pub struct Request<'a> {
    pub feedback: Option<&'a str>,
    pub goal: &'a str,
    pub tools: &'a [ToolSpec],
    pub previous: &'a [Exchange],
}

pub trait Model {
    /// 上一次请求的确认用量。无回执不等于零。
    fn billed_tokens(&self) -> Option<u64> {
        None
    }
    fn set_output_limit(&mut self, _tokens: u64) {}
    fn retry_after(&self) -> Option<std::time::Duration> {
        None
    }
    fn respond(
        &mut self,
        request: Request<'_>,
    ) -> impl Future<Output = Result<Turn, ModelError>> + Send;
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
    async fn respond(&mut self, request: Request<'_>) -> Result<Turn, ModelError> {
        if request.goal.is_empty() || request.goal != self.goal || request.tools != self.tools {
            return Err(ModelError::InvalidRequest);
        }
        let next = self
            .turns
            .get(self.sent)
            .ok_or(ModelError::ScriptExhausted)?;
        match (self.turns[..self.sent].last(), request.previous) {
            (None, []) => {}
            (Some(Turn::ToolCalls { calls }), feedback)
                if calls.len() == feedback.len()
                    && calls.iter().zip(feedback).all(|(original, e)| {
                        e.call == *original
                            && e.result.call_id == original.id
                            && e.result.outcome == self.expected_result
                    }) => {}
            _ => return Err(ModelError::InvalidFeedback),
        }
        self.sent += 1;
        Ok(next.clone())
    }
}
