//! 验证无头并发调度器：通过通用 Platform 接口完成多题提交、持久化、只读检查与断点续跑。
use serde_json::{Value, json};
use spore::competition::{
    adapter::FakeCompetition,
    platform::FakePlatform,
    runner::{AssembledTask, Runner, RunnerConfig, TaskAssembler, TaskContext},
    strategy::Strategy,
};
use spore::llm::{Model, ModelError, Request, Turn};
use spore::observer::{JsonlObserver, Observer};
use spore::tool::ToolCall;
use spore::tool::registry::Registry;
use std::collections::VecDeque;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

struct ScriptedModel {
    turns: VecDeque<Turn>,
    counter: Arc<AtomicUsize>,
}

impl Model for ScriptedModel {
    async fn respond(&mut self, _request: Request<'_>) -> Result<Turn, ModelError> {
        self.counter.fetch_add(1, Ordering::SeqCst);
        self.turns.pop_front().ok_or(ModelError::ScriptExhausted)
    }
}

struct DemoAssembler {
    calls: Arc<AtomicUsize>,
}

impl TaskAssembler for DemoAssembler {
    type Model = ScriptedModel;
    type LocalTools = Registry<'static>;

    fn assemble(
        &self,
        ctx: &TaskContext<'_>,
    ) -> Result<AssembledTask<Self::Model, Self::LocalTools>, String> {
        let answer = match ctx.question.id.as_str() {
            "A" => "338350",
            "B" => "42",
            "C" => "18",
            _ => "0",
        };
        let mut turns = VecDeque::new();
        turns.push_back(Turn::ToolCalls {
            calls: vec![ToolCall {
                id: "sub-1".into(),
                name: "submit_answer".into(),
                arguments: json!({"answer": answer}),
            }],
            text: None,
        });
        turns.push_back(Turn::Final {
            text: answer.into(),
        });
        let reg = Registry::with_allowed_list(&ctx.workspace, ["read_text".into()])
            .map_err(|e| e.to_string())?;
        Ok(AssembledTask {
            model: ScriptedModel {
                turns,
                counter: self.calls.clone(),
            },
            tools: reg,
            system: Some("通用测试提示".into()),
            goal: ctx.question.description.clone(),
        })
    }
}

#[tokio::test]
async fn headless_runner_completes_persists_and_resumes_without_rerunning_solved() {
    let dir = tempfile::tempdir().unwrap();
    let fake: FakeCompetition =
        serde_json::from_str(include_str!("fixtures/contest.json")).unwrap();
    let platform = Arc::new(FakePlatform::new(fake, None).with_poll_step_ms(15));
    let calls = Arc::new(AtomicUsize::new(0));
    let assembler = Arc::new(DemoAssembler {
        calls: calls.clone(),
    });
    let trace_path = dir.path().join("events.jsonl");
    let observer: Arc<dyn Observer> = Arc::new(JsonlObserver::open(&trace_path, false).unwrap());

    let cfg = RunnerConfig {
        run_id: "headless-run-1".into(),
        database: dir.path().join("state.db"),
        workspace_root: dir.path().join("workspaces"),
        strategy: Strategy::Dynamic,
        max_agents: 3,
        max_execution: 2,
        max_models: 3,
        max_tools: 2,
        max_rounds_per_task: 6,
        task_timeout: Duration::from_secs(10),
        context_bytes: 64 * 1024,
        output_bytes: 8192,
        allow_envs: false,
        hint_budget: 0,
        max_submissions_per_task: 3,
        only_question: None,
        max_tasks: None,
        db_reserve_bytes: None,
    };

    let summary = Runner::execute(
        cfg.clone(),
        platform.clone(),
        assembler.clone(),
        Some(observer.clone()),
    )
    .await
    .unwrap();
    assert_eq!(summary.solved, 3);
    assert_eq!(summary.total, 3);
    assert_eq!(summary.score.as_ref().unwrap().net, 800);
    // 平台在 submit_answer 当轮确认 Accepted 后立即结题，不再浪费额外模型轮次。
    let first_calls = calls.load(Ordering::SeqCst);
    assert_eq!(first_calls, 3);

    // 只读状态查询不阻塞且反映完整进度
    let snap = Runner::inspect(&cfg.database, &cfg.run_id).unwrap();
    assert_eq!(snap.state, "completed");
    assert_eq!(snap.tasks.len(), 3);
    assert!(snap.tasks.iter().all(|t| t.state == "completed"));

    // JSONL 事件轨迹非空且每行合法 JSON
    let lines = fs::read_to_string(&trace_path).unwrap();
    assert!(lines.lines().count() >= 6);
    for line in lines.lines() {
        let parsed: Value = serde_json::from_str(line).unwrap();
        assert!(parsed["ts_ms"].is_u64());
    }

    // 同一 run_id 再次运行应跳过已完成题目，模型调用次数不增加
    let resumed = Runner::execute(cfg, platform, assembler, Some(observer))
        .await
        .unwrap();
    assert_eq!(resumed.solved, 3);
    assert_eq!(calls.load(Ordering::SeqCst), first_calls);
}
