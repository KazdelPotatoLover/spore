//! 离线演练：只有模型响应和等待时间是预设的，调度、工具、子任务与验收走真实路径。
use futures_util::future::join_all;
use serde_json::json;
use spore::{
    agent::{
        Agent, Task,
        delegation::{Book, Family, Limits},
    },
    kernel::runtime::Runtime,
    llm::{Model, ModelError, Request, Turn},
    tool::{FixtureTools, ToolCall},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub const QUESTIONS: usize = 10;
pub const AGENTS: usize = 4;
pub const MODELS: usize = 2;

pub fn runtime() -> Arc<Runtime> {
    Arc::new(Runtime::new(AGENTS, 2, MODELS, 2).unwrap())
}

pub async fn run(rt: &Arc<Runtime>) {
    // 每批预留一个子任务名额，避免所有父任务同时占满存续池。
    let width = AGENTS - 1;
    for start in (1..=QUESTIONS).step_by(width) {
        let batch = start..=(start + width - 1).min(QUESTIONS);
        join_all(batch.map(|n| solve(rt, n, n == start))).await;
    }
}

async fn solve(rt: &Arc<Runtime>, n: usize, delegate: bool) {
    let task = Task {
        id: format!("q{n}"),
        goal: format!("计算 {n} + 7"),
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut agent = Agent::new(&task, 8, deadline);
    let book = Book::new(
        &task.id,
        Limits {
            tokens: 30_000,
            spent: 0,
            in_flight: 0,
            active: 1,
            total: 1,
            deadline,
            permissions: vec!["fixture_sum".into()],
        },
    )
    .unwrap();
    let mut tools = Family::new(rt.clone(), book, FixtureTools::default(), move |_| {
        (
            DrillModel {
                a: n as i64,
                b: 7,
                delegate: false,
            },
            FixtureTools::default(),
        )
    })
    .unwrap();
    let expected = (n + 7).to_string();
    let _ = rt
        .run(
            &mut agent,
            &mut DrillModel {
                a: n as i64,
                b: 7,
                delegate,
            },
            &mut tools,
            |s| s == expected,
        )
        .await;
}

pub struct DrillModel {
    pub a: i64,
    pub b: i64,
    pub delegate: bool,
}

impl Model for DrillModel {
    async fn respond(&mut self, req: Request<'_>) -> Result<Turn, ModelError> {
        tokio::time::sleep(Duration::from_millis(
            1200 + 250 * (self.a.unsigned_abs() % 3),
        ))
        .await;
        let (name, arguments) = match req.previous.first() {
            None if self.delegate => (
                "agent_spawn",
                json!({
                    "goal":req.goal, "requested_permissions":["fixture_sum"],
                    "limits":{"tokens":12000,"timeout_ms":30000}
                }),
            ),
            None => ("fixture_sum", json!({"a":self.a,"b":self.b})),
            Some(e) => {
                let result = e
                    .result
                    .outcome
                    .as_ref()
                    .map_err(|_| ModelError::Protocol)?;
                match e.call.name.as_str() {
                    "agent_spawn" => ("agent_wait", json!({"child_id":result["child_id"]})),
                    "agent_wait" => {
                        return Ok(Turn::Final {
                            text: result["status"]["completed"]
                                .as_str()
                                .ok_or(ModelError::Protocol)?
                                .into(),
                        });
                    }
                    _ => {
                        return Ok(Turn::Final {
                            text: result.to_string(),
                        });
                    }
                }
            }
        };
        Ok(Turn::ToolCalls {
            text: None,
            calls: vec![ToolCall {
                id: name.into(),
                name: name.into(),
                arguments,
            }],
        })
    }
}
