use serde_json::json;
use spore::agent::{Agent, State, StopReason, Task};
use spore::llm::{FakeModel, Model, ModelError, Request, Turn};
use spore::tool::{FixtureTools, ToolCall, Tools};
use std::time::{Duration, Instant};

struct Slow;
impl Model for Slow {
    async fn respond(&mut self, _: Request<'_>) -> Result<Turn, ModelError> {
        std::future::pending().await
    }
}

fn task() -> Task {
    Task {
        id: "test".into(),
        goal: "直接回答".into(),
    }
}

#[tokio::test(start_paused = true)]
async fn timeout_and_cancellation_release_the_request() {
    let task = task();
    for (cancel_after, reason) in [
        (1, StopReason::Cancelled),
        (60, StopReason::Model(ModelError::Timeout)),
    ] {
        let mut agent = Agent::new(&task, 2, Instant::now() + Duration::from_secs(90));
        agent
            .run_until(
                &mut Slow,
                &mut FixtureTools::default(),
                Instant::now,
                |_| false,
                tokio::time::sleep(Duration::from_secs(cancel_after)),
            )
            .await;
        assert_eq!(agent.state(), &State::Stopped(reason));
        assert_eq!(agent.model_calls(), 1);
        assert_eq!(agent.in_flight(), 0);
    }
}
#[tokio::test]
async fn direct_answer_takes_one_turn_and_size_limits_precede_dispatch_or_acceptance() {
    let allowed = FixtureTools::default();
    for (goal, text, state, calls) in [
        (
            "直接回答".into(),
            "ok".into(),
            State::Completed("ok".into()),
            1,
        ),
        (
            "题".repeat(24000),
            "ok".into(),
            State::Stopped(StopReason::InputLimit),
            0,
        ),
        (
            "直接回答".into(),
            "x".repeat(8193),
            State::Stopped(StopReason::OutputLimit),
            1,
        ),
    ] {
        let task = Task { goal, ..task() };
        let turns = [Turn::Final { text }];
        let mut model = FakeModel::new(&task.goal, allowed.definitions(), &turns, Ok(json!(null)));
        let mut agent = Agent::new(&task, 2, Instant::now() + Duration::from_secs(2));
        let mut tools = FixtureTools::default();
        agent
            .run(&mut model, &mut tools, Instant::now, |_| true)
            .await;
        assert_eq!(agent.state(), &state);
        assert_eq!(agent.model_calls(), calls);
        assert_eq!(tools.executions(), 0);
    }
}

struct Repeat(usize);
impl Model for Repeat {
    async fn respond(&mut self, req: Request<'_>) -> Result<Turn, ModelError> {
        assert_eq!(req.feedback.is_some(), self.0 >= 2);
        self.0 += 1;
        Ok(Turn::ToolCalls {
            text: None,
            calls: vec![ToolCall {
                id: self.0.to_string(),
                name: "fixture_sum".into(),
                arguments: json!({"a":1,"b":2}),
            }],
        })
    }
}

#[tokio::test]
async fn changed_call_ids_do_not_hide_stagnation() {
    let task = task();
    let mut agent = Agent::new(&task, 10, Instant::now() + Duration::from_secs(2));
    agent
        .run(
            &mut Repeat(0),
            &mut FixtureTools::default(),
            Instant::now,
            |_| false,
        )
        .await;
    assert_eq!(agent.state(), &State::Stopped(StopReason::NoProgress));
    assert_eq!(agent.model_calls(), 4);
}
#[tokio::test]
async fn truncation_and_handoff_do_not_reset_the_stagnation_guard() {
    struct Interrupted {
        repeated: Repeat,
        truncated: bool,
    }
    impl Model for Interrupted {
        fn output_truncated(&self) -> bool {
            self.truncated
        }
        async fn respond(&mut self, req: Request<'_>) -> Result<Turn, ModelError> {
            if self.repeated.0 == 2 && !self.truncated {
                self.truncated = true;
                return Err(ModelError::Protocol);
            }
            if self.truncated {
                assert!(req.feedback.unwrap().contains("截断"));
                assert_eq!(req.previous.len(), 1);
                self.truncated = false;
            }
            self.repeated.respond(req).await
        }
    }
    let task = task();
    let mut agent = Agent::new(&task, 9, Instant::now() + Duration::from_secs(2));
    agent.set_truncation_retries(1);
    agent.track_progress(std::num::NonZeroUsize::new(3));
    let mut model = Interrupted {
        repeated: Repeat(0),
        truncated: false,
    };
    agent
        .run(
            &mut model,
            &mut FixtureTools::default(),
            Instant::now,
            |_| false,
        )
        .await;
    assert_eq!(agent.state(), &State::Stopped(StopReason::NoProgress));
    assert_eq!(agent.model_calls(), 5);
    assert_eq!(
        agent.progress_summary().unwrap(),
        "工具统计=[fixture_sum:4]；输出截断1次"
    );
}

#[tokio::test]
async fn invalid_batch_is_rejected_before_any_tool_runs() {
    let task = task();
    let allowed = FixtureTools::default();
    let call = ToolCall {
        id: "same".into(),
        name: "fixture_sum".into(),
        arguments: json!({"a":1,"b":2}),
    };
    for (calls, text) in [
        (vec![], None),
        (vec![call.clone(); 2], None),
        (vec![call.clone(); 9], None),
        (vec![call], Some("x".repeat(8192))),
    ] {
        let turns = [Turn::ToolCalls { calls, text }];
        let mut model = FakeModel::new(&task.goal, allowed.definitions(), &turns, Ok(json!(3)));
        let mut agent = Agent::new(&task, 1, Instant::now() + Duration::from_secs(2));
        let mut tools = FixtureTools::default();
        agent
            .run(&mut model, &mut tools, Instant::now, |_| true)
            .await;
        assert_eq!(agent.state(), &State::Stopped(StopReason::InvalidBatch));
        assert_eq!(tools.executions(), 0);
    }
}
struct Large;
impl Tools for Large {
    fn definitions(&self) -> &[spore::tool::ToolSpec] {
        &[]
    }
    async fn invoke(&self, call: &ToolCall) -> spore::tool::ToolResult {
        spore::tool::ToolResult {
            call_id: call.id.clone(),
            outcome: Ok(json!("原始资料".repeat(500))),
        }
    }
}

struct Window(bool);

struct Evidence {
    limit: usize,
    batches: usize,
    refused: Option<usize>,
}

impl Model for Evidence {
    async fn respond(&mut self, r: Request<'_>) -> Result<Turn, ModelError> {
        let bytes = serde_json::to_vec(&r).unwrap().len();
        assert!(bytes <= self.limit);
        if self.batches > 0 {
            let latest = &r.previous[0];
            assert_eq!(latest.call.arguments["n"], self.batches);
            assert!(latest.result.outcome.as_ref().unwrap().is_string());
        }
        if self.refused.is_none() {
            assert_eq!(r.history.len(), self.batches.saturating_sub(1));
        }
        if self.batches < 16 {
            self.batches += 1;
            return Ok(Turn::ToolCalls {
                text: Some(format!("第 {} 份资料", self.batches)),
                calls: vec![ToolCall {
                    id: "read".into(),
                    name: "data".into(),
                    arguments: json!({"n":self.batches}),
                }],
            });
        }
        let first = &r.history[0];
        assert_eq!(first.assistant.as_deref(), Some("第 1 份资料"));
        let fact = first.exchanges[0].result.outcome.as_ref().unwrap();
        if let Some(original) = self.refused {
            assert!(bytes < original);
            assert_eq!(
                r.history.last().unwrap().exchanges[0].call.arguments["n"],
                15
            );
        } else if self.limit < 64 * 1024 {
            assert_eq!(fact["bytes"], 6002);
            self.refused = Some(bytes);
            return Err(ModelError::ContextLimit);
        } else {
            assert!(
                r.history.iter().all(|t| t.exchanges[0]
                    .result
                    .outcome
                    .as_ref()
                    .unwrap()
                    .is_string())
            );
        }
        let text = if let Some(s) = fact.as_str() {
            s.len().to_string()
        } else {
            fact["preview"].as_str().unwrap().into()
        };
        Ok(Turn::Final { text })
    }
}

#[tokio::test]
async fn long_session_compacts_only_on_pressure_and_retries_with_less() {
    let task = task();
    for (limit, requests) in [(12 * 1024, 18), (128 * 1024, 17)] {
        let mut model = Evidence {
            limit,
            batches: 0,
            refused: None,
        };
        let mut agent = Agent::new(&task, 20, Instant::now() + Duration::from_secs(5));
        agent.context_window(limit, |v| Some(v.as_str()?.len().to_string()));
        agent
            .run(&mut model, &mut Large, Instant::now, |s| s == "6000")
            .await;
        assert_eq!(agent.state(), &State::Completed("6000".into()));
        assert_eq!((model.batches, agent.model_calls()), (16, requests));
    }
}
impl Model for Window {
    async fn respond(&mut self, r: Request<'_>) -> Result<Turn, ModelError> {
        assert_eq!(r.goal, "直接回答");
        if r.previous.is_empty() {
            return Ok(Turn::ToolCalls {
                text: None,
                calls: vec![ToolCall {
                    id: "id".into(),
                    name: "data".into(),
                    arguments: json!({}),
                }],
            });
        }
        let e = &r.previous[0];
        assert_eq!(e.call.id, e.result.call_id);
        if self.0 {
            return Err(ModelError::ContextLimit);
        }
        assert_eq!(e.result.outcome.as_ref().unwrap()["truncated"], true);
        Ok(Turn::Final { text: "ok".into() })
    }
}

#[tokio::test]
async fn summary_failure_falls_back_and_provider_refusal_is_bounded() {
    let task = task();
    for provider in [false, true] {
        let mut agent = Agent::new(&task, 9, Instant::now() + Duration::from_secs(2));
        agent.context_window(if provider { 64000 } else { 1024 }, |_| None);
        agent
            .run(&mut Window(provider), &mut Large, Instant::now, |_| true)
            .await;
        let expected = if provider {
            State::Stopped(StopReason::InputLimit)
        } else {
            State::Completed("ok".into())
        };
        assert_eq!(agent.state(), &expected);
        assert_eq!(agent.model_calls(), if provider { 3 } else { 2 });
        assert!(
            agent.previous()[0]
                .result
                .outcome
                .as_ref()
                .unwrap()
                .is_string()
        );
    }
}
