use std::sync::Arc;
use std::time::Instant;

use serde::Deserialize;

use crate::llm::{Exchange, ModelError, Round};
use crate::observer::Observer;
use crate::tool::{ToolCall, ToolResult};

mod context;
pub mod delegation;
mod executor;
mod progress;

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

/// 每个任务独占会话。只在产生下一轮时移交上一轮，不复制题面或历史。
pub struct Agent<'a> {
    task: &'a Task,
    system: Option<Box<str>>,
    dialogue: &'a [(&'a str, &'a str)],
    state: State,
    history: Vec<Round>,
    latest: Round,
    input_limit: usize,
    output_limit: usize,
    answer_limit: usize,
    max_truncation_retries: u8,
    progress: Option<Box<progress::Progress>>,
    checkpoint_interval: usize,
    summarize: fn(&serde_json::Value) -> Option<String>,
    observer: Option<Arc<dyn Observer>>,
    repeats: u8,
    model_calls: usize,
    max_rounds: usize,
    deadline: Instant,
    recent_notes: Vec<Box<str>>,
}

impl<'a> Agent<'a> {
    pub fn new(task: &'a Task, max_rounds: usize, deadline: Instant) -> Self {
        Self {
            task,
            system: None,
            dialogue: &[],
            state: State::Ready,
            history: Vec::new(),
            latest: Round::default(),
            input_limit: context::INPUT_BYTES,
            output_limit: context::OUTPUT_BYTES,
            answer_limit: context::OUTPUT_BYTES,
            max_truncation_retries: 0,
            progress: None,
            checkpoint_interval: 0,
            summarize: |_| None,
            observer: None,
            repeats: 0,
            model_calls: 0,
            max_rounds,
            deadline,
            recent_notes: Vec::new(),
        }
    }

    /// 设置可选的系统级指令，由模型适配器作为 system/instructions 发送。
    pub fn set_system(&mut self, prompt: impl Into<Box<str>>) {
        let prompt = prompt.into();
        self.system = (!prompt.trim().is_empty()).then_some(prompt);
    }

    /// 设置单次模型输出（候选文本或工具调用批次）及单个工具结果的内部 JSON 字节上限。
    pub fn set_output_limit(&mut self, bytes: usize) {
        self.output_limit = bytes.clamp(1024, context::MAX_OUTPUT_BYTES);
        self.answer_limit = self.output_limit;
    }

    /// 长回答不需要扩大工具调用批次或单条工具结果的字节上限。
    #[cfg(feature = "console")]
    pub(crate) fn set_answer_limit(&mut self, bytes: usize) {
        self.answer_limit = bytes.clamp(context::OUTPUT_BYTES, context::MAX_OUTPUT_BYTES);
    }

    /// 设置输出长度截断（`finish_reason=length` / `max_output_tokens`）时的可恢复引导次数，默认 0。
    pub fn set_truncation_retries(&mut self, retries: u8) {
        self.max_truncation_retries = retries;
    }

    /// 设置长会话阶段性反思提醒的轮次间隔（0 表示关闭），到达间隔时清空旧思维链并注入换路提示。
    pub fn set_checkpoint_interval(&mut self, rounds: usize) {
        self.checkpoint_interval = rounds;
    }

    /// 挂载轻量运行事件观测器，未设置时零额外开销。
    pub fn set_observer(&mut self, observer: Arc<dyn Observer>) {
        self.observer = Some(observer);
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn with_dialogue(mut self, dialogue: &'a [(&'a str, &'a str)]) -> Self {
        self.dialogue = dialogue;
        self
    }

    /// 内部 JSON 默认 64 KiB，确认服务窗口后可按题设置，最多 256 KiB；不预分配。
    /// 摘要函数只处理本地数据，不从这里递归发模型请求。
    pub fn context_window(
        &mut self,
        bytes: usize,
        summarize: fn(&serde_json::Value) -> Option<String>,
    ) {
        self.input_limit = bytes.min(context::MAX_INPUT_BYTES);
        self.summarize = summarize;
    }

    pub fn previous(&self) -> &[Exchange] {
        &self.latest.exchanges
    }

    /// 返回本会话最近保留的公开阶段性文字结论（最多 2 条），便于多波次任务自动交接。
    pub fn recent_notes(&self) -> &[Box<str>] {
        &self.recent_notes
    }

    pub(super) fn push_note(&mut self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let end = trimmed.floor_char_boundary(trimmed.len().min(320));
        let snippet: Box<str> = trimmed[..end].into();
        if self.recent_notes.last().is_some_and(|n| *n == snippet) {
            return;
        }
        if self.recent_notes.len() >= 2 {
            self.recent_notes.remove(0);
        }
        self.recent_notes.push(snippet);
    }

    fn clear_prior_reasoning(&mut self) {
        for round in &mut self.history {
            round.reasoning = None;
        }
        self.latest.reasoning = None;
    }

    fn sweep_excess_reasoning(&mut self) {
        const MAX_RETAINED_REASONING_ROUNDS: usize = 4;
        const MAX_ACCUMULATED_REASONING_BYTES: usize = 32 * 1024;
        if self.history.len() > MAX_RETAINED_REASONING_ROUNDS {
            let trim_end = self.history.len() - MAX_RETAINED_REASONING_ROUNDS;
            for round in &mut self.history[..trim_end] {
                round.reasoning = None;
            }
        }
        if self.history.len() <= 2 {
            return;
        }
        let total: usize = self
            .history
            .iter()
            .filter_map(|r| r.reasoning.as_deref().map(str::len))
            .sum();
        if total > MAX_ACCUMULATED_REASONING_BYTES {
            let keep_from = self.history.len() - 2;
            for round in &mut self.history[..keep_from] {
                round.reasoning = None;
            }
        }
    }

    fn record(&mut self, round: Round) {
        let has_feedback = round.feedback.is_some();
        let last = std::mem::replace(&mut self.latest, round);
        if !last.exchanges.is_empty() || last.assistant.is_some() {
            self.history.push(last);
        }
        if has_feedback {
            // 用户/系统纠偏后永久清理此前历史中的推理链，避免下一轮重新回填旧思维链导致 KV Cache 抖动。
            self.clear_prior_reasoning();
        } else {
            self.sweep_excess_reasoning();
        }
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
            context::limit_result_with(result, self.output_limit);
        }
        let repeated = calls.len() == self.latest.exchanges.len()
            && calls.iter().zip(&results).zip(&self.latest.exchanges).all(
                |((call, result), old)| {
                    call.name == old.call.name
                        && call.arguments == old.call.arguments
                        && result.outcome == old.result.outcome
                },
            );
        self.repeats = if repeated { self.repeats + 1 } else { 1 };
        let exchanges = calls
            .drain(..)
            .zip(results)
            .map(|(call, result)| Exchange { call, result })
            .collect();
        self.record(Round {
            exchanges,
            feedback: repeated.then_some("重复调用没有新信息，请改变策略。"),
            assistant: None,
            reasoning: None,
        });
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

    #[test]
    fn reasoning_sliding_window_trims_rounds_older_than_four() {
        let task = Task {
            id: "win".into(),
            goal: "长会话".into(),
        };
        let mut agent = Agent::new(&task, 20, Instant::now());
        for i in 1..=7 {
            agent.record(Round {
                assistant: Some(format!("note-{i}").into()),
                reasoning: Some(format!("think-{i}").into()),
                ..Round::default()
            });
        }
        // history 包含 1..=6 共 6 轮，仅最近 4 轮（索引 2..6）保留 reasoning
        assert_eq!(agent.history.len(), 6);
        assert!(agent.history[0].reasoning.is_none());
        assert!(agent.history[1].reasoning.is_none());
        assert!(agent.history[2..].iter().all(|r| r.reasoning.is_some()));
    }
}
