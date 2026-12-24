use futures_util::FutureExt;
use std::panic::AssertUnwindSafe;
use std::time::Instant;

use super::{Agent, State, StopReason, context};
use crate::kernel::scheduler::Scheduler;
use crate::llm::{Model, Request, Round, Turn, gateway};
use crate::observer::Event;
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
        if let Some(obs) = &self.observer {
            obs.record(Event::AgentStart {
                task_id: self.task.id.clone(),
            });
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
        if let Some(obs) = &self.observer {
            let (state, reason) = match &self.state {
                State::Completed(_) => ("completed".to_owned(), Some("accepted".to_owned())),
                State::Stopped(r) => ("stopped".to_owned(), Some(format!("{r:?}"))),
                other => (format!("{other:?}"), None),
            };
            obs.record(Event::AgentEnd {
                task_id: self.task.id.clone(),
                state,
                model_calls: self.model_calls,
                reason,
            });
        }
        self.history = Vec::new();
        #[cfg(feature = "console")]
        crate::kernel::monitor::phase("closing");
        tools.finish().await;
        #[cfg(feature = "console")]
        crate::kernel::monitor::phase(match self.state {
            State::Completed(_) => "done",
            State::Stopped(StopReason::Cancelled) => "cancelled",
            _ => "failed",
        });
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
        let reserve_last = self.progress.as_ref().is_some_and(|p| p.reserves_answer());
        let mut retry_limit = None;
        let mut truncation_retries = 0u8;
        while self.state == State::Ready {
            if self.model_calls >= self.max_rounds {
                self.state = State::Stopped(StopReason::RoundLimit);
                break;
            }
            if now() >= self.deadline {
                self.state = State::Stopped(StopReason::Deadline);
                break;
            }

            // 截断不是一次有效的工具回合。只修改本次发送视图，不覆盖判重依据和旧反馈。
            let feedback = if truncation_retries > 0 {
                let can_execute = tools.definitions().iter().any(|t| t.name == "exec");
                Some(truncation_feedback(truncation_retries, can_execute))
            } else {
                self.latest.feedback
            };
            let handoff = self
                .progress
                .as_mut()
                .and_then(|progress| progress.handoff(self.model_calls, self.max_rounds, feedback));
            let final_only = handoff.as_ref().is_some_and(|h| h.final_only);
            let request = Request {
                system: self.system.as_deref(),
                dialogue: self.dialogue,
                history: &[],
                assistant: self.latest.assistant.as_deref(),
                reasoning: self.latest.reasoning.as_deref(),
                feedback: handoff.as_ref().map(|h| h.feedback.as_str()).or(feedback),
                goal: &self.task.goal,
                tools: if final_only { &[] } else { tools.definitions() },
                previous: &self.latest.exchanges,
            };
            let mut view = Vec::new();
            let Some((request, bytes)) = context::prepare(
                request,
                &mut self.history,
                &mut view,
                retry_limit.unwrap_or(self.input_limit),
                self.summarize,
            ) else {
                self.state = State::Stopped(StopReason::InputLimit);
                break;
            };
            self.state = State::WaitingForModel;
            #[cfg(feature = "console")]
            if handoff.is_some() {
                crate::kernel::monitor::handoff();
            }
            #[cfg(feature = "console")]
            crate::kernel::monitor::phase("queued");
            let Some(reply) = scheduler
                .wait(
                    Phase::WaitingModel,
                    gateway::request(
                        model,
                        request,
                        &budget.models,
                        &mut self.model_calls,
                        self.max_rounds,
                        reserve_last,
                    ),
                )
                .await
            else {
                self.state = State::Ready;
                continue;
            };
            drop(view);
            if let Some(obs) = &self.observer {
                let (ok, tool_calls, error) = match &reply {
                    Ok(Turn::ToolCalls { calls, .. }) => (true, calls.len(), None),
                    Ok(Turn::Final { .. }) => (true, 0, None),
                    Err(err) => (false, 0, Some(format!("{err:?}"))),
                };
                obs.record(Event::ModelDone {
                    task_id: self.task.id.clone(),
                    round: self.model_calls,
                    ok,
                    tool_calls,
                    billed_tokens: model.billed_tokens(),
                    error,
                });
            }
            let retried = retry_limit.take().is_some();
            let truncated =
                matches!(reply, Err(crate::llm::ModelError::Protocol)) && model.output_truncated();
            if truncated && let Some(progress) = &mut self.progress {
                progress.truncations += 1;
            }
            let mut assistant = None;
            let mut reasoning = None;
            let output_limit = self.output_limit;
            self.state = match reply {
                Err(crate::llm::ModelError::ContextLimit) if !retried => {
                    retry_limit = Some(bytes - 1);
                    State::Ready
                }
                Err(crate::llm::ModelError::ContextLimit) => State::Stopped(StopReason::InputLimit),
                Err(crate::llm::ModelError::Protocol)
                    if truncated
                        && truncation_retries < self.max_truncation_retries
                        && self.model_calls < self.max_rounds =>
                {
                    truncation_retries += 1;
                    #[cfg(feature = "console")]
                    crate::kernel::monitor::truncation_retry();
                    let _ = model.bump_output_limit();
                    self.clear_prior_reasoning();
                    State::Ready
                }
                Err(error) => State::Stopped(StopReason::Model(error)),
                Ok(Turn::Final { ref text }) if text.len() > self.answer_limit => {
                    State::Stopped(StopReason::OutputLimit)
                }
                Ok(Turn::Final { text }) => {
                    truncation_retries = 0;
                    let accepted = validate(&text);
                    if let Some(obs) = &self.observer {
                        obs.record(Event::Candidate {
                            task_id: self.task.id.clone(),
                            round: self.model_calls,
                            accepted,
                        });
                    }
                    if accepted {
                        State::Completed(text)
                    } else if self.model_calls < self.max_rounds {
                        self.push_note(&text);
                        self.record(Round {
                            assistant: Some(text.into()),
                            feedback: Some("候选答案未通过验收，请重新检查。"),
                            ..Round::default()
                        });
                        State::Ready
                    } else {
                        self.push_note(&text);
                        State::Stopped(StopReason::RejectedAnswer)
                    }
                }
                Ok(Turn::ToolCalls { .. }) if final_only => State::Stopped(StopReason::RoundLimit),
                Ok(Turn::ToolCalls { calls, text }) => {
                    truncation_retries = 0;
                    let remaining =
                        output_limit.saturating_sub(text.as_ref().map_or(0, String::len));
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
                        reasoning = model.take_reasoning().map(String::into_boxed_str);
                        State::WaitingForTool(calls)
                    }
                }
            };

            if let State::WaitingForTool(calls) = &self.state {
                tools.begin_round(&self.task.id, self.model_calls);
                #[cfg(feature = "console")]
                crate::kernel::monitor::phase(if calls.iter().any(|c| c.name == "agent_wait") {
                    "child"
                } else {
                    "tool"
                });
                if now() >= self.deadline {
                    self.state = State::Stopped(StopReason::Deadline);
                    break;
                }
                let started = Instant::now();
                let results = scheduler
                    .wait(
                        Phase::WaitingTools,
                        crate::tool::executor::batch(tools, calls, &budget.tools),
                    )
                    .await;
                if let Some(obs) = &self.observer {
                    let elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                    for (call, res) in calls.iter().zip(&results) {
                        obs.record(Event::ToolDone {
                            task_id: self.task.id.clone(),
                            round: self.model_calls,
                            call_id: call.id.clone(),
                            tool: call.name.clone(),
                            ok: res.outcome.is_ok(),
                            error: res.outcome.as_ref().err().map(|e| format!("{e:?}")),
                            elapsed_ms,
                        });
                    }
                }
                if !self.complete_batch(self.model_calls, results) {
                    self.state = State::Stopped(StopReason::MismatchedResult);
                } else {
                    if let Some(note) = assistant.as_deref() {
                        self.push_note(note);
                    }
                    self.latest.assistant = assistant;
                    self.latest.reasoning = reasoning;
                    self.record_tools(tools.definitions());
                    if let Some(answer) = tools.completed_answer() {
                        self.state = State::Completed(answer);
                    } else if self.state == State::Ready && self.latest.feedback.is_none() {
                        if self.checkpoint_interval > 0
                            && self.max_rounds >= 10
                            && self.model_calls + 1 == self.max_rounds
                        {
                            self.clear_prior_reasoning();
                            self.latest.feedback = Some(wrapup_feedback());
                        } else if self.checkpoint_interval > 0
                            && self.model_calls > 0
                            && self.model_calls.is_multiple_of(self.checkpoint_interval)
                        {
                            self.clear_prior_reasoning();
                            self.latest.feedback = Some(checkpoint_feedback());
                        } else if let Some(advisory) = tools.round_advisory() {
                            self.latest.feedback = Some(advisory);
                        }
                    }
                }
            }
        }
    }
}

fn checkpoint_feedback() -> &'static str {
    "阶段检查：当前任务已推进较多轮次仍未完成。请暂停对同一失败方案的微小修补，先用简短要点梳理已证实事实与已排除路径（可写入 PROGRESS.md），随后切换到新的分析切入点或更高效的验证方式；尽量在单轮内完成小脚本编写与执行以减少拆轮开销。"
}

fn wrapup_feedback() -> &'static str {
    "已到达本波次轮次预算的最后一步：若当前尚无法直接提交最终答案，请优先用 write_text 将已证实事实、已排除的无效路径、关键中间结论与下一步最优先验证方向简洁写入 PROGRESS.md，以便后续波次直接接力，避免重复摸底。"
}

fn truncation_feedback(retries: u8, can_execute: bool) -> &'static str {
    if !can_execute {
        return match retries {
            1 => {
                "上次输出因长度上限被截断，未执行本次工具调用。请简明地重新回答，优先给出结论和必要依据。"
            }
            2 => "输出已连续两次被截断。请缩短到核心结论和最关键的证据，省略过程。",
            _ => "输出多次被截断。请只给出最短的完整回答。",
        };
    }
    match retries {
        1 => {
            "上一次输出因达到长度上限被截断，未执行任何工具。请停止长篇心算或完整推导，用简短判断立刻调用一个工具（如编写小脚本验证假设或查看关键信息）。"
        }
        2 => {
            "已连续两次因输出过长被截断！严禁在回复中展开大段推理，请直接输出最短的工具调用参数，把所有计算与验证交给脚本或工具分步执行。"
        }
        _ => {
            "已连续多次因思考过长导致截断且无任何进展！请立刻放弃复杂心算，只调用一个最简单的工具探测或运行一段 10 行以内的小脚本获取实际反馈。"
        }
    }
}
