use std::time::Instant;

use serde::Deserialize;

use crate::llm::{Exchange, ModelError};
use crate::tool::{ToolCall, ToolResult};

mod context;
pub mod delegation;
mod executor;

#[derive(Debug, Deserialize)]
pub struct Task {
    pub id: String,
    pub goal: String,
}

#[derive(Debug, PartialEq)]
pub enum State {
    Ready,
    WaitingForModel,
    WaitingForTool(Vec<ToolCall>),
    Completed(String),
    Stopped(StopReason),
}

#[derive(Debug, PartialEq, Eq)]
pub enum StopReason {
    RoundLimit,
    Deadline,
    Cancelled,
    WorkerFailed,
    InputLimit,
    OutputLimit,
    NoProgress,
    Model(ModelError),
    InvalidBatch,
    MismatchedResult,
    RejectedAnswer,
}

/// 一个根任务的串行执行状态，只保留最近一次完整的调用与回填。
pub struct Agent<'a> {
    task: &'a Task,
    state: State,
    previous: Vec<Exchange>,
    input_limit: usize,
    summarize: fn(&serde_json::Value) -> Option<String>,
    repeats: u8,
    feedback: Option<&'static str>,
    model_calls: usize,
    max_rounds: usize,
    deadline: Instant,
}

impl<'a> Agent<'a> {
    pub fn new(task: &'a Task, max_rounds: usize, deadline: Instant) -> Self {
        Self {
            task,
            state: State::Ready,
            previous: Vec::new(),
            input_limit: context::INPUT_BYTES,
            summarize: |_| None,
            repeats: 0,
            feedback: None,
            model_calls: 0,
            max_rounds,
            deadline,
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// 以内部编码字节限制当前题。摘要函数只处理本地数据，不从这里递归发模型请求。
    pub fn context_window(
        &mut self,
        bytes: usize,
        summarize: fn(&serde_json::Value) -> Option<String>,
    ) {
        self.input_limit = bytes.min(context::INPUT_BYTES);
        self.summarize = summarize;
    }

    pub fn previous(&self) -> &[Exchange] {
        &self.previous
    }

    pub fn model_calls(&self) -> usize {
        self.model_calls
    }

    /// 离线路径只有一个在途位置，由等待状态独占，不另设可漂移的计数器。
    pub fn in_flight(&self) -> usize {
        usize::from(matches!(
            self.state,
            State::WaitingForModel | State::WaitingForTool(_)
        ))
    }

    /// 调用 ID 仅在本轮有效。重复或迟到的结果不能唤醒已结束的任务。
    pub fn complete_batch(&mut self, round: usize, mut results: Vec<ToolResult>) -> bool {
        let State::WaitingForTool(calls) = &mut self.state else {
            return false;
        };
        if round != self.model_calls
            || calls.len() != results.len()
            || calls.iter().zip(&results).any(|(c, r)| c.id != r.call_id)
        {
            return false;
        }
        for result in &mut results {
            context::limit_result(result);
        }
        let repeated = calls.len() == self.previous.len()
            && calls
                .iter()
                .zip(&results)
                .zip(&self.previous)
                .all(|((call, result), old)| {
                    call.name == old.call.name
                        && call.arguments == old.call.arguments
                        && result.outcome == old.result.outcome
                });
        self.repeats = if repeated { self.repeats + 1 } else { 1 };
        self.feedback = repeated.then_some("重复调用没有新信息，请改变策略。");
        self.previous = calls
            .drain(..)
            .zip(results)
            .map(|(call, result)| Exchange { call, result })
            .collect();
        self.state = if self.repeats >= 4 {
            State::Stopped(StopReason::NoProgress)
        } else {
            State::Ready
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_matching_round_and_call_release_the_pending_slot() {
        let task = Task {
            id: "q".into(),
            goal: "求和".into(),
        };
        let mut agent = Agent::new(&task, 3, Instant::now());
        agent.model_calls = 2;
        agent.state = State::WaitingForTool(vec![ToolCall {
            id: "same-id".into(),
            name: "fixture_sum".into(),
            arguments: json!({"a": 1, "b": 2}),
        }]);
        let result = |id: &str| {
            vec![ToolResult {
                call_id: id.into(),
                outcome: Ok(json!(3)),
            }]
        };
        assert!(!agent.complete_batch(1, result("same-id")));
        assert!(!agent.complete_batch(2, result("wrong-id")));
        assert_eq!(agent.in_flight(), 1);
        assert!(agent.previous().is_empty());
        assert!(agent.complete_batch(2, result("same-id")));
        assert!(!agent.complete_batch(2, result("same-id")));
        assert_eq!(agent.in_flight(), 0);
        assert_eq!(agent.state(), &State::Ready);
    }
}
