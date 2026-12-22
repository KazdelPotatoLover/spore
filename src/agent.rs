use std::time::Instant;

use serde::Deserialize;

use crate::llm::{Exchange, Model, ModelError, Request, Turn};
use crate::tool::{ToolCall, ToolResult, Tools};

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
            model_calls: 0,
            max_rounds,
            deadline,
        }
    }

    pub fn state(&self) -> &State {
        &self.state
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
    pub fn complete_batch(&mut self, round: usize, results: Vec<ToolResult>) -> bool {
        let State::WaitingForTool(calls) = &mut self.state else {
            return false;
        };
        if round != self.model_calls
            || calls.len() != results.len()
            || calls.iter().zip(&results).any(|(c, r)| c.id != r.call_id)
        {
            return false;
        }
        self.previous = calls
            .drain(..)
            .zip(results)
            .map(|(call, result)| Exchange { call, result })
            .collect();
        self.state = State::Ready;
        true
    }

    /// 每次派发前读取注入的时钟，候选答案由调用方验收。
    pub async fn run(
        &mut self,
        model: &mut impl Model,
        tools: &mut impl Tools,
        mut now: impl FnMut() -> Instant,
        validate: impl Fn(&str) -> bool,
    ) {
        while self.state == State::Ready {
            if self.model_calls >= self.max_rounds {
                self.state = State::Stopped(StopReason::RoundLimit);
                break;
            }
            if now() >= self.deadline {
                self.state = State::Stopped(StopReason::Deadline);
                break;
            }

            self.state = State::WaitingForModel;
            self.model_calls += 1;
            let reply = model
                .respond(Request {
                    goal: &self.task.goal,
                    tools: tools.definitions(),
                    previous: self.previous.as_ref(),
                })
                .await;
            self.state = match reply {
                Err(error) => State::Stopped(StopReason::Model(error)),
                Ok(Turn::Final { text }) if validate(&text) => State::Completed(text),
                Ok(Turn::Final { .. }) => State::Stopped(StopReason::RejectedAnswer),
                Ok(Turn::ToolCalls { calls }) => {
                    if calls.is_empty()
                        || calls.len() > 8
                        || calls.iter().enumerate().any(|(i, c)| {
                            c.id.trim().is_empty()
                                || calls[..i].iter().any(|prior| prior.id == c.id)
                        })
                    {
                        State::Stopped(StopReason::InvalidBatch)
                    } else {
                        State::WaitingForTool(calls)
                    }
                }
            };

            if let State::WaitingForTool(calls) = &self.state {
                if now() >= self.deadline {
                    self.state = State::Stopped(StopReason::Deadline);
                    break;
                }
                let results = crate::tool::executor::batch(tools, calls).await;
                if !self.complete_batch(self.model_calls, results) {
                    self.state = State::Stopped(StopReason::MismatchedResult);
                }
            }
        }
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
