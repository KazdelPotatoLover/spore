use std::time::{Duration, Instant};

use super::{Agent, State, StopReason, context};
use crate::llm::{Model, ModelError, Request, Turn};
use crate::tool::Tools;

impl Agent<'_> {
    pub async fn run(
        &mut self,
        model: &mut impl Model,
        tools: &mut impl Tools,
        now: impl FnMut() -> Instant,
        validate: impl Fn(&str) -> bool,
    ) {
        self.run_until(model, tools, now, validate, std::future::pending())
            .await;
    }

    /// 取消与截止优先于继续派发。当前模型请求和内存工具均由本次调用持有。
    pub async fn run_until(
        &mut self,
        model: &mut impl Model,
        tools: &mut impl Tools,
        now: impl FnMut() -> Instant,
        validate: impl Fn(&str) -> bool,
        cancel: impl Future<Output = ()>,
    ) {
        if self.state != State::Ready {
            return;
        }
        let deadline = self.deadline.into();
        tokio::select! {
            biased;
            _ = cancel => self.state = State::Stopped(StopReason::Cancelled),
            _ = tokio::time::sleep_until(deadline) => self.state = State::Stopped(StopReason::Deadline),
            _ = self.drive(model, tools, now, validate) => {}
        }
    }

    /// 每次派发前读取注入的时钟，候选答案由调用方验收。
    async fn drive(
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

            let request = Request {
                feedback: self.feedback,
                goal: &self.task.goal,
                tools: tools.definitions(),
                previous: self.previous.as_ref(),
            };
            if !context::fits(&request, context::INPUT_BYTES) {
                self.state = State::Stopped(StopReason::InputLimit);
                break;
            }
            self.state = State::WaitingForModel;
            self.model_calls += 1;
            let reply = tokio::time::timeout(Duration::from_secs(30), model.respond(request))
                .await
                .unwrap_or(Err(ModelError::Timeout));
            self.state = match reply {
                Err(error) => State::Stopped(StopReason::Model(error)),
                Ok(Turn::Final { ref text }) if text.len() > context::OUTPUT_BYTES => {
                    State::Stopped(StopReason::OutputLimit)
                }
                Ok(Turn::Final { text }) if validate(&text) => State::Completed(text),
                Ok(Turn::Final { .. }) if self.model_calls < self.max_rounds => {
                    self.feedback = Some("候选答案未通过验收，请重新检查。");
                    State::Ready
                }
                Ok(Turn::Final { .. }) => State::Stopped(StopReason::RejectedAnswer),
                Ok(Turn::ToolCalls { calls }) => {
                    if calls.is_empty()
                        || calls.len() > 8
                        || !context::fits(&calls, context::OUTPUT_BYTES)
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
                tokio::task::yield_now().await;
                if now() >= self.deadline {
                    self.state = State::Stopped(StopReason::Deadline);
                    break;
                }
                let results = crate::tool::executor::batch(tools, calls).await;
                if !self.complete_batch(self.model_calls, results) {
                    self.state = State::Stopped(StopReason::MismatchedResult);
                }
            }
            if self.state == State::Ready {
                tokio::task::yield_now().await;
            }
        }
    }
}
