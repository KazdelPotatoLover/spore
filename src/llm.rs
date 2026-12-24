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
    ToolCalls {
        calls: Vec<ToolCall>,
        /// 仅保留公开的 assistant 正文，不把它当作候选答案。
        #[serde(default)]
        text: Option<String>,
    },
    Final {
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Exchange {
    pub call: ToolCall,
    pub result: ToolResult,
}

/// 已结束的一轮；同一批中的调用与回填同序，ID 不跨轮关联。
#[derive(Default, serde::Serialize)]
pub struct Round {
    pub assistant: Option<Box<str>>,
    /// 可选的推理链正文（用于支持思考模型在同一工具调用链路内的连贯上下文透传）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Box<str>>,
    pub exchanges: Box<[Exchange]>,
    pub feedback: Option<&'static str>,
}

#[derive(Clone, Copy, Default, serde::Serialize)]
pub struct Request<'a> {
    /// 可选系统级约束或角色指令；未设置时不序列化，保持默认协议极简。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<&'a str>,
    /// 同一会话中已完成的公开问答。使用原生角色，不将旧回答拼进用户指令。
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub dialogue: &'a [(&'a str, &'a str)],
    /// 最近一轮之前的历史，按时间升序。最近一轮单列，允许只压缩其发送视图。
    pub history: &'a [Round],
    pub assistant: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<&'a str>,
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
    fn request_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }
    /// 上一次协议失败是否明确由输出长度截断（如 `finish_reason=length` / `max_output_tokens`）导致。
    fn output_truncated(&self) -> bool {
        false
    }
    /// 当输出被长度上限截断且启用恢复时，尝试适度放宽单次输出上限。
    fn bump_output_limit(&mut self) -> bool {
        false
    }
    /// 取出最近一次响应附带的推理链正文（仅在思考模型返回时存在）。
    fn take_reasoning(&mut self) -> Option<String> {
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
            (Some(Turn::Final { text }), [])
                if request.assistant == Some(text.as_str()) && request.feedback.is_some() => {}
            (Some(Turn::ToolCalls { calls, text }), feedback)
                if request.assistant == text.as_deref()
                    && calls.len() == feedback.len()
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
