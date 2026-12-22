use serde::Deserialize;
use serde_json::{Value, json};
use spore::llm::{Exchange, FakeModel, Model, ModelError, Request, Turn};
use spore::tool::{FixtureTools, Tools};

#[derive(Deserialize)]
struct Fixture {
    case: String,
    task: Task,
    model_turns: Vec<Turn>,
    expected: Expected,
}

#[derive(Deserialize)]
struct Task {
    id: String,
    goal: String,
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

#[test]
fn fake_requires_the_goal_allowed_tools_and_matching_exchange() {
    let f = sum_once();
    assert_eq!(f.case, "sum_once");
    assert_eq!(f.task.id, "q-sum");
    let allowed = FixtureTools::default();
    let mut model = FakeModel::new(
        &f.task.goal,
        allowed.definitions(),
        &f.model_turns,
        Ok(f.expected.tool_result),
    );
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
            text: f.expected.answer
        })
    );
    assert_eq!(model.turns_sent(), f.expected.model_calls);
    assert_eq!(tools.executions(), f.expected.tool_calls);
    assert_eq!(model.respond(second), Err(ModelError::ScriptExhausted));
}
