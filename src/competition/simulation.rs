//! 固定题集和可推进的赛场时钟。脚本与判题器独立，不读取标准答案。
use super::{
    adapter::FakeCompetition,
    strategy::{Stage, Strategy},
    submission::Score,
};
use crate::{
    agent::{Agent, State, StopReason, Task},
    kernel::runtime::Runtime,
    llm::{FakeModel, Turn},
    tool::{FixtureTools, ToolCall, Tools},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize)]
pub struct Simulation {
    platform: FakeCompetition,
    strategy: Strategy,
    stages: Vec<Stage>,
    now: u64,
    models: usize,
    tools: usize,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct Report<'a> {
    pub case: &'a str,
    pub strategy: Strategy,
    pub score: Score,
    pub model_calls: usize,
    pub tool_calls: usize,
    pub unsubmitted: usize,
}

impl Simulation {
    pub fn new(strategy: Strategy) -> Self {
        let platform: FakeCompetition =
            serde_json::from_str(include_str!("../../tests/fixtures/contest.json"))
                .expect("内置算术题集");
        let stages = vec![Stage::Ready { since: 0 }; platform.paper().questions.len()];
        Self {
            platform,
            strategy,
            stages,
            now: 0,
            models: 0,
            tools: 0,
        }
    }

    /// 一次派发一题；只有单轮脚本可能跨过截止，届时不得提交。
    pub async fn step(&mut self, runtime: &Runtime) -> Result<bool, &'static str> {
        let paper = self.platform.paper();
        let Some(i) = self.strategy.next(paper, &self.stages, self.now) else {
            return Ok(false);
        };
        let q = &paper.questions[i];
        let task = Task {
            id: q.id.clone(),
            goal: q.description.clone(),
        };
        let (cost, turns) = match task.id.as_str() {
            "A" => (
                35,
                vec![Turn::Final {
                    text: "暂无结果".into(),
                }],
            ),
            "B" => (
                14,
                vec![
                    Turn::ToolCalls {
                        calls: vec![ToolCall {
                            id: "sum".into(),
                            name: "fixture_sum".into(),
                            arguments: json!({"a":12,"b":30}),
                        }],
                    },
                    Turn::Final { text: "42".into() },
                ],
            ),
            "C" => (14, vec![Turn::Final { text: "18".into() }]),
            _ => return Err("题目缺少模拟脚本"),
        };
        let allowed = FixtureTools::default();
        let mut tools = FixtureTools::default();
        let mut model = FakeModel::new(&task.goal, allowed.definitions(), &turns, Ok(json!(42)));
        let mut agent = Agent::new(&task, turns.len(), Instant::now() + Duration::from_secs(5));
        runtime
            .run(&mut agent, &mut model, &mut tools, |s| {
                s.parse::<u64>().is_ok()
            })
            .await
            .map_err(|_| "模拟赛未获运行名额")?;
        self.models += agent.model_calls();
        self.tools += tools.executions();
        self.now = (self.now + cost).min(paper.deadline_ms);
        self.stages[i] = match agent.state() {
            _ if self.now >= paper.deadline_ms => Stage::Expired,
            State::Completed(text) => Stage::Submitted(
                self.platform
                    .submit(&task.id, &task.id, text, self.now)
                    .ok_or("模拟提交被拒绝")?,
            ),
            State::Stopped(StopReason::RejectedAnswer) => Stage::Stalled,
            _ => return Err("模拟脚本未按预期结束"),
        };
        Ok(true)
    }

    pub fn report(&self) -> Report<'_> {
        let paper = self.platform.paper();
        // 结束后推进到所有判题均可查询；中途只显示当前已确认分数。
        let at = if self.strategy.next(paper, &self.stages, self.now).is_some() {
            self.now
        } else {
            u64::MAX
        };
        Report {
            case: &paper.id,
            strategy: self.strategy,
            score: self.platform.score(at),
            model_calls: self.models,
            tool_calls: self.tools,
            unsubmitted: self
                .stages
                .iter()
                .filter(|s| !matches!(s, Stage::Submitted(_)))
                .count(),
        }
    }
}
