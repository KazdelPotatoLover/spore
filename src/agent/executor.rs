use futures_util::FutureExt;
use std::panic::AssertUnwindSafe;
use std::time::Instant;

use super::{Agent, State, StopReason, context};
use crate::kernel::scheduler::Scheduler;
use crate::llm::{Model, Request, Round, Turn, gateway};
use crate::resource::budget::Budget;
use crate::task::manager::Phase;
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
        self.run_with(
            model,
            tools,
            now,
            validate,
            cancel,
            &Budget::new(1, 1, 1, 4),
        )
        .await;
    }

    pub(crate) async fn run_with(
        &mut self,
        model: &mut impl Model,
        tools: &mut impl Tools,
        now: impl FnMut() -> Instant,
        validate: impl Fn(&str) -> bool,
        cancel: impl Future<Output = ()>,
        budget: &Budget,
    ) {
        if self.state != State::Ready {
            return;
        }
        let deadline = self.deadline.into();
        tokio::select! {
            biased;
            _ = cancel => self.state = State::Stopped(StopReason::Cancelled),
            _ = tokio::time::sleep_until(deadline) => self.state = State::Stopped(StopReason::Deadline),
            result = AssertUnwindSafe(self.drive(model, tools, now, validate, budget)).catch_unwind() => {
                if result.is_err() { self.state = State::Stopped(StopReason::WorkerFailed); }
            }
        }
        tools.finish().await;
    }

    /// 每次派发前读取注入的时钟，候选答案由调用方验收。
    async fn drive(
        &mut self,
        model: &mut impl Model,
        tools: &mut impl Tools,
        mut now: impl FnMut() -> Instant,
        validate: impl Fn(&str) -> bool,
        budget: &Budget,
    ) {
        let mut scheduler = Scheduler::start(budget).await;
        let mut force_compact = false;
        while self.state == State::Ready {
            if self.model_calls >= self.max_rounds {
                self.state = State::Stopped(StopReason::RoundLimit);
                break;
            }
            if now() >= self.deadline {
                self.state = State::Stopped(StopReason::Deadline);
                break;
            }

            let mut request = Request {
                history: &self.history,
                assistant: self.latest.assistant.as_deref(),
                feedback: self.latest.feedback,
                goal: &self.task.goal,
                tools: tools.definitions(),
                previous: &self.latest.exchanges,
            };
            while !request.history.is_empty()
                && (force_compact || !context::fits(&request, self.input_limit))
            {
                request.history = &request.history[1..];
                force_compact = false;
            }
            let removed = self.history.len() - request.history.len();
            let compacted = force_compact || !context::fits(&request, self.input_limit);
            let view;
            if compacted {
                let Some(smaller) = context::compact(request.previous, self.summarize) else {
                    self.state = State::Stopped(StopReason::InputLimit);
                    break;
                };
                view = smaller;
                request.previous = &view;
                if !context::fits(&request, self.input_limit) {
                    self.state = State::Stopped(StopReason::InputLimit);
                    break;
                }
            }
            self.state = State::WaitingForModel;
            let reply = scheduler
                .wait(
                    Phase::WaitingModel,
                    gateway::request(
                        model,
                        request,
                        &budget.models,
                        &mut self.model_calls,
                        self.max_rounds,
                    ),
                )
                .await;
            self.history.drain(..removed);
            force_compact = false;
            let mut assistant = None;
            self.state = match reply {
                Err(crate::llm::ModelError::ContextLimit) if !compacted && removed == 0 => {
                    force_compact = true;
                    State::Ready
                }
                Err(crate::llm::ModelError::ContextLimit) => State::Stopped(StopReason::InputLimit),
                Err(error) => State::Stopped(StopReason::Model(error)),
                Ok(Turn::Final { ref text }) if text.len() > context::OUTPUT_BYTES => {
                    State::Stopped(StopReason::OutputLimit)
                }
                Ok(Turn::Final { text }) if validate(&text) => State::Completed(text),
                Ok(Turn::Final { text }) if self.model_calls < self.max_rounds => {
                    self.record(Round {
                        assistant: Some(text.into()),
                        feedback: Some("候选答案未通过验收，请重新检查。"),
                        ..Round::default()
                    });
                    State::Ready
                }
                Ok(Turn::Final { .. }) => State::Stopped(StopReason::RejectedAnswer),
                Ok(Turn::ToolCalls { calls, text }) => {
                    let remaining =
                        context::OUTPUT_BYTES.saturating_sub(text.as_ref().map_or(0, String::len));
                    if calls.is_empty()
                        || calls.len() > 8
                        || !context::fits(&calls, remaining)
                        || calls.iter().enumerate().any(|(i, c)| {
                            c.id.trim().is_empty()
                                || calls[..i].iter().any(|prior| prior.id == c.id)
                        })
                    {
                        State::Stopped(StopReason::InvalidBatch)
                    } else {
                        assistant = text.map(String::into_boxed_str);
                        State::WaitingForTool(calls)
                    }
                }
            };

            if let State::WaitingForTool(calls) = &self.state {
                tools.begin_round(&self.task.id, self.model_calls);
                if now() >= self.deadline {
                    self.state = State::Stopped(StopReason::Deadline);
                    break;
                }
                let results = scheduler
                    .wait(
                        Phase::WaitingTools,
                        crate::tool::executor::batch(tools, calls, &budget.tools),
                    )
                    .await;
                if !self.complete_batch(self.model_calls, results) {
                    self.state = State::Stopped(StopReason::MismatchedResult);
                } else {
                    self.latest.assistant = assistant;
                }
            }
        }
    }
}
