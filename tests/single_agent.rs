use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use spore::agent::{Agent, State, StopReason, Task};
use spore::llm::{Exchange, FakeModel, Model, ModelError, Request, Turn};
use spore::tool::{FixtureTools, ToolError, Tools};

#[derive(Deserialize)]
struct Fixture {
    case: String,
    task: Task,
    model_turns: Vec<Turn>,
    expected: Expected,
}

#[derive(Deserialize)]
struct Expected {
    tool_result: Value,
    answer: String,
    model_calls: usize,
    tool_calls: usize,
}

fn sum_once() -> Fixture {
    serde_json::from_str(include_str!("fixtures/sum_once.json")).unwrap()
}

impl Fixture {
    fn model<'a>(&'a self, allowed: &'a FixtureTools) -> FakeModel<'a> {
        FakeModel::new(
            &self.task.goal,
            allowed.definitions(),
            &self.model_turns,
            Ok(self.expected.tool_result.clone()),
        )
    }
}

#[test]
fn fake_requires_the_goal_allowed_tools_and_matching_exchange() {
    let f = sum_once();
    assert_eq!(f.case, "sum_once");
    assert_eq!(f.task.id, "q-sum");
    let allowed = FixtureTools::default();
    let mut model = f.model(&allowed);
    let first = Request {
        goal: &f.task.goal,
        tools: allowed.definitions(),
        previous: None,
    };
    for bad in [
        Request { goal: "", ..first },
        Request {
            tools: &[],
            ..first
        },
    ] {
        assert_eq!(model.respond(bad), Err(ModelError::InvalidRequest));
    }
    let Turn::ToolCalls { calls: [call] } = model.respond(first).unwrap() else {
        panic!("首轮应请求工具");
    };
    assert_eq!(call.id, "call-1");
    let mut tools = FixtureTools::default();
    let result = tools.invoke(&call);
    let exchange = Exchange { call, result };
    assert_eq!(model.respond(first), Err(ModelError::InvalidFeedback));
    let mut wrong_call = exchange.clone();
    wrong_call.call.arguments = json!({"a": 18, "b": 24});
    let mut wrong_id = exchange.clone();
    wrong_id.result.call_id = "call-2".into();
    let mut wrong_value = exchange.clone();
    wrong_value.result.outcome = Ok(json!(41));
    for wrong in [wrong_call, wrong_id, wrong_value] {
        let request = Request {
            previous: Some(&wrong),
            ..first
        };
        assert_eq!(model.respond(request), Err(ModelError::InvalidFeedback));
    }
    let second = Request {
        previous: Some(&exchange),
        ..first
    };
    assert_eq!(
        model.respond(second),
        Ok(Turn::Final {
            text: f.expected.answer.clone()
        })
    );
    assert_eq!(model.turns_sent(), f.expected.model_calls);
    assert_eq!(tools.executions(), f.expected.tool_calls);
    assert_eq!(model.respond(second), Err(ModelError::ScriptExhausted));
}

#[test]
fn sum_once_completes_and_ignores_late_completion() {
    let f = sum_once();
    let allowed = FixtureTools::default();
    let mut model = f.model(&allowed);
    let mut tools = FixtureTools::default();
    let now = Instant::now();
    let mut agent = Agent::new(&f.task, 2, now + Duration::from_secs(1));
    let validate = |text: &str| text == f.expected.answer;
    let initial = agent.in_flight();
    assert_eq!(initial, 0);
    agent.run(&mut model, &mut tools, || now, validate);

    assert_eq!(agent.state(), &State::Completed("42".into()));
    assert_eq!(agent.in_flight(), initial);
    let exchange = agent.previous().unwrap().clone();
    assert_eq!(exchange.call.id, "call-1");
    assert_eq!(exchange.result.call_id, "call-1");
    assert_eq!(exchange.result.outcome, Ok(f.expected.tool_result.clone()));
    assert!(!agent.complete_tool(1, exchange.result.clone()));
    agent.run(&mut model, &mut tools, || now, validate);
    assert_eq!(agent.previous(), Some(&exchange));
    assert_eq!(agent.state(), &State::Completed("42".into()));
    assert_eq!(agent.model_calls(), f.expected.model_calls);
    assert_eq!(model.turns_sent(), 2);
    assert_eq!(tools.executions(), f.expected.tool_calls);
    assert_eq!(tools.executions(), 1);
    println!(
        "{}: {:?}, 假模型 {} 次，工具 {} 次",
        f.task.id,
        agent.state(),
        agent.model_calls(),
        tools.executions()
    );
}

#[test]
fn repeated_unknown_tool_stops_before_the_next_request() {
    let f = sum_once();
    let mut turn = f.model_turns[0].clone();
    let Turn::ToolCalls { calls: [call] } = &mut turn else {
        unreachable!()
    };
    call.name = "not_registered".into();
    let turns = vec![turn; 4];
    let allowed = FixtureTools::default();
    let mut model = FakeModel::new(
        &f.task.goal,
        allowed.definitions(),
        &turns,
        Err(ToolError::UnknownTool),
    );
    let mut tools = FixtureTools::default();
    let now = Instant::now();
    let mut agent = Agent::new(&f.task, 3, now + Duration::from_secs(1));
    agent.run(&mut model, &mut tools, || now, |_| panic!("没有候选答案"));
    assert_eq!(agent.state(), &State::Stopped(StopReason::RoundLimit));
    assert_eq!(
        agent.previous().unwrap().result.outcome,
        Err(ToolError::UnknownTool)
    );
    assert_eq!(agent.model_calls(), 3);
    assert_eq!(model.turns_sent(), 3);
    assert_eq!(tools.executions(), 0);
    assert_eq!(agent.in_flight(), 0);
}

#[test]
fn rejected_answer_does_not_complete_the_task() {
    let mut f = sum_once();
    f.model_turns[1] = Turn::Final { text: "41".into() };
    let allowed = FixtureTools::default();
    let mut model = f.model(&allowed);
    let mut tools = FixtureTools::default();
    let now = Instant::now();
    let mut agent = Agent::new(&f.task, 2, now + Duration::from_secs(1));
    agent.run(
        &mut model,
        &mut tools,
        || now,
        |text| text == f.expected.answer,
    );
    assert_eq!(agent.state(), &State::Stopped(StopReason::RejectedAnswer));
    assert_eq!(tools.executions(), 1);
    assert_eq!(agent.in_flight(), 0);
}

#[test]
fn deadline_between_model_and_tool_prevents_execution() {
    let f = sum_once();
    let allowed = FixtureTools::default();
    let mut model = f.model(&allowed);
    let mut tools = FixtureTools::default();
    let now = Instant::now();
    let deadline = now + Duration::from_secs(1);
    let mut clock = [now, deadline].into_iter();
    let mut agent = Agent::new(&f.task, 2, deadline);
    agent.run(&mut model, &mut tools, || clock.next().unwrap(), |_| false);
    assert_eq!(agent.state(), &State::Stopped(StopReason::Deadline));
    assert_eq!(agent.model_calls(), 1);
    assert_eq!(tools.executions(), 0);
    assert_eq!(agent.in_flight(), 0);
}
