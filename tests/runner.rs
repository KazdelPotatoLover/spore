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
        max_active_envs: None,
        max_waves: 1,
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

struct WaveCheckModel {
    question_id: String,
    wave_attempt: usize,
    saw_handoff: Arc<std::sync::Mutex<Option<String>>>,
}

impl Model for WaveCheckModel {
    async fn respond(&mut self, request: Request<'_>) -> Result<Turn, ModelError> {
        if self.question_id == "A" && self.wave_attempt == 2 {
            *self.saw_handoff.lock().unwrap() = Some(request.goal.to_owned());
        }
        let answer = match (self.question_id.as_str(), self.wave_attempt) {
            // 第一波 A 提交错误答案并耗尽轮次；第二波应收到工作区产物与续攻提示并提交正确答案。
            ("A", 1) => "wrong-guess",
            ("A", _) => "338350",
            ("B", _) => "42",
            ("C", _) => "18",
            _ => "0",
        };
        Ok(Turn::ToolCalls {
            calls: vec![ToolCall {
                id: format!("sub-{}-{}", self.question_id, self.wave_attempt),
                name: "submit_answer".into(),
                arguments: json!({"answer": answer}),
            }],
            text: (self.question_id == "A" && self.wave_attempt == 1)
                .then(|| "第一波已排除边界情况，下一步改用精确公式".into()),
        })
    }
}

struct WaveAssembler {
    attempts_a: Arc<AtomicUsize>,
    saw_handoff: Arc<std::sync::Mutex<Option<String>>>,
}

impl TaskAssembler for WaveAssembler {
    type Model = WaveCheckModel;
    type LocalTools = Registry<'static>;

    fn assemble(
        &self,
        ctx: &TaskContext<'_>,
    ) -> Result<AssembledTask<Self::Model, Self::LocalTools>, String> {
        let wave_attempt = if ctx.question.id == "A" {
            let n = self.attempts_a.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 {
                fs::write(ctx.workspace.join("notes.txt"), "prior-work")
                    .map_err(|e| e.to_string())?;
                fs::write(
                    ctx.workspace.join("PROGRESS.md"),
                    "已确认输入规模与目标公式",
                )
                .map_err(|e| e.to_string())?;
            }
            n
        } else {
            1
        };
        let reg = Registry::with_allowed_list(&ctx.workspace, ["read_text".into()])
            .map_err(|e| e.to_string())?;
        Ok(AssembledTask {
            model: WaveCheckModel {
                question_id: ctx.question.id.clone(),
                wave_attempt,
                saw_handoff: self.saw_handoff.clone(),
            },
            tools: reg,
            system: None,
            goal: ctx.question.description.clone(),
        })
    }
}

#[tokio::test]
async fn multi_wave_retries_unsolved_with_handoff_and_queues_env_slots() {
    let dir = tempfile::tempdir().unwrap();
    let fake: FakeCompetition =
        serde_json::from_str(include_str!("fixtures/contest.json")).unwrap();
    let platform = Arc::new(FakePlatform::new(fake, None).with_poll_step_ms(15));
    let attempts_a = Arc::new(AtomicUsize::new(0));
    let saw_handoff = Arc::new(std::sync::Mutex::new(None));
    let assembler = Arc::new(WaveAssembler {
        attempts_a: attempts_a.clone(),
        saw_handoff: saw_handoff.clone(),
    });

    let cfg = RunnerConfig {
        run_id: "multi-wave-1".into(),
        database: dir.path().join("state.db"),
        workspace_root: dir.path().join("ws"),
        strategy: Strategy::Dynamic,
        max_agents: 3,
        max_execution: 3,
        max_models: 4,
        max_tools: 4,
        max_rounds_per_task: 1,
        task_timeout: Duration::from_secs(10),
        context_bytes: 64 * 1024,
        output_bytes: 8192,
        allow_envs: false,
        max_active_envs: Some(1),
        max_waves: 2,
        hint_budget: 0,
        max_submissions_per_task: 4,
        only_question: None,
        max_tasks: None,
        db_reserve_bytes: None,
    };

    let summary = Runner::execute(cfg, platform.clone(), assembler, None)
        .await
        .unwrap();
    assert_eq!(summary.solved, 3);
    assert_eq!(attempts_a.load(Ordering::SeqCst), 2);
    let task_a = summary.tasks.iter().find(|t| t.question_id == "A").unwrap();
    assert_eq!(task_a.status, "completed");
    // 第一波 1 次错提 + 第二波 1 次正确提交，跨波次幂等键不冲突且次数累计准确。
    assert_eq!(task_a.submissions, 2);
    assert_eq!(task_a.model_calls, 2);
    let handoff = saw_handoff.lock().unwrap().clone().unwrap();
    assert!(handoff.contains("第 2 轮接力续攻"));
    assert!(handoff.contains("RoundLimit"));
    assert!(handoff.contains("notes.txt"));
    assert!(handoff.contains("工具统计"));
    assert!(handoff.contains("已确认输入规模与目标公式"));
    assert!(handoff.contains("末期阶段要点"));
    assert!(handoff.contains("第一波已排除边界情况"));

    // 验证 LeaseCoordinator 满槽平滑排队：第 2 个并发 open 等待第 1 个 close 后立即成功。
    struct EnvStubPlatform {
        seq: AtomicUsize,
    }
    impl spore::competition::platform::Platform for EnvStubPlatform {
        async fn fetch_paper(
            &self,
        ) -> Result<spore::competition::adapter::Paper, spore::competition::platform::PlatformError>
        {
            Err(spore::competition::platform::PlatformError::Unsupported)
        }
        async fn submit(
            &self,
            _question_id: &str,
            _idempotency_key: &str,
            _answer: &str,
        ) -> Result<
            spore::competition::platform::SubmitReceipt,
            spore::competition::platform::PlatformError,
        > {
            Err(spore::competition::platform::PlatformError::Unsupported)
        }
        async fn open_instance(
            &self,
            question_id: &str,
        ) -> Result<
            spore::competition::platform::InstanceInfo,
            spore::competition::platform::PlatformError,
        > {
            let n = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(spore::competition::platform::InstanceInfo {
                question_id: question_id.to_owned(),
                external_ref: n.to_string(),
                endpoint: format!("http://127.0.0.1:{}", 18000 + n),
                expires_at_ms: None,
            })
        }
        async fn close_instance(
            &self,
            _question_id: &str,
            _external_ref: &str,
        ) -> Result<(), spore::competition::platform::PlatformError> {
            Ok(())
        }
    }

    let env_plat = Arc::new(EnvStubPlatform {
        seq: AtomicUsize::new(0),
    });
    let db_path = dir.path().join("lease_queue.db");
    let mut store = spore::storage::sqlite::Store::open(&db_path).unwrap();
    store.start("lease-run", i64::MAX, 0, &["A", "B"]).unwrap();
    let coord = Arc::new(
        spore::competition::tools::LeaseCoordinator::new(
            Arc::new(std::sync::Mutex::new(store)),
            "lease-run".into(),
            0,
            None,
        )
        .with_env_limit(1, Duration::from_secs(2)),
    );
    assert!(coord.reconcile(env_plat.as_ref()).await.unwrap());
    let first = coord.open(env_plat.as_ref(), "A").await.unwrap();
    assert_eq!(first.lease.epoch, 1);

    let coord_wait = coord.clone();
    let plat_wait = env_plat.clone();
    let waiter = tokio::spawn(async move { coord_wait.open(plat_wait.as_ref(), "B").await });
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!waiter.is_finished());
    assert!(coord.close(env_plat.as_ref(), "A").await.unwrap());
    let second = waiter.await.unwrap().unwrap();
    assert_eq!(second.lease.epoch, 2);
    assert!(coord.close(env_plat.as_ref(), "B").await.unwrap());
}

#[tokio::test]
async fn balanced_strategy_interleaves_fast_and_hard_questions() {
    let dir = tempfile::tempdir().unwrap();
    let fake: FakeCompetition = serde_json::from_value(json!({
        "paper": {
            "id": "balanced-paper",
            "deadline_ms": 60_000,
            "questions": [
                {"id": "E500", "name": "E500", "description": "solve E500", "kind": "demo", "points": 500, "requires_env": true},
                {"id": "E100", "name": "E100", "description": "solve E100", "kind": "demo", "points": 100, "requires_env": true},
                {"id": "E200", "name": "E200", "description": "solve E200", "kind": "demo", "points": 200, "requires_env": true},
                {"id": "Q500", "name": "Q500", "description": "solve Q500", "kind": "demo", "points": 500},
                {"id": "Q400", "name": "Q400", "description": "solve Q400", "kind": "demo", "points": 400},
                {"id": "Q300", "name": "Q300", "description": "solve Q300", "kind": "demo", "points": 300},
                {"id": "Q200", "name": "Q200", "description": "solve Q200", "kind": "demo", "points": 200},
                {"id": "Q100B", "name": "Q100B", "description": "solve Q100B", "kind": "demo", "points": 100},
                {"id": "Q100A", "name": "Q100A", "description": "solve Q100A", "kind": "demo", "points": 100}
            ]
        },
        "judge_ms": 5,
        "answers": {
            "E500": "ans-E500",
            "E100": "ans-E100",
            "E200": "ans-E200",
            "Q500": "ans-Q500",
            "Q400": "ans-Q400",
            "Q300": "ans-Q300",
            "Q200": "ans-Q200",
            "Q100B": "ans-Q100B",
            "Q100A": "ans-Q100A"
        },
        "hints": {}
    }))
    .unwrap();
    let platform = Arc::new(FakePlatform::new(fake, None).with_poll_step_ms(5));
    let seen_order = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));

    struct OrderAssembler {
        seen_order: Arc<std::sync::Mutex<Vec<String>>>,
    }
    impl TaskAssembler for OrderAssembler {
        type Model = ScriptedModel;
        type LocalTools = Registry<'static>;

        fn assemble(
            &self,
            ctx: &TaskContext<'_>,
        ) -> Result<AssembledTask<Self::Model, Self::LocalTools>, String> {
            self.seen_order
                .lock()
                .unwrap()
                .push(ctx.question.id.clone());
            let mut turns = VecDeque::new();
            turns.push_back(Turn::ToolCalls {
                calls: vec![ToolCall {
                    id: format!("s-{}", ctx.question.id),
                    name: "submit_answer".into(),
                    arguments: json!({"answer": format!("ans-{}", ctx.question.id)}),
                }],
                text: None,
            });
            let reg = Registry::with_allowed_list(&ctx.workspace, ["read_text".into()])
                .map_err(|e| e.to_string())?;
            Ok(AssembledTask {
                model: ScriptedModel {
                    turns,
                    counter: Arc::new(AtomicUsize::new(0)),
                },
                tools: reg,
                system: None,
                goal: ctx.question.description.clone(),
            })
        }
    }

    let cfg = RunnerConfig {
        run_id: "balanced-1".into(),
        database: dir.path().join("state.db"),
        workspace_root: dir.path().join("ws"),
        strategy: Strategy::Balanced,
        max_agents: 1,
        max_execution: 1,
        max_models: 1,
        max_tools: 1,
        max_rounds_per_task: 4,
        task_timeout: Duration::from_secs(10),
        context_bytes: 64 * 1024,
        output_bytes: 8192,
        allow_envs: false,
        max_active_envs: None,
        max_waves: 1,
        hint_budget: 0,
        max_submissions_per_task: 2,
        only_question: None,
        max_tasks: None,
        db_reserve_bytes: None,
    };

    let summary = Runner::execute(
        cfg,
        platform,
        Arc::new(OrderAssembler {
            seen_order: seen_order.clone(),
        }),
        None,
    )
    .await
    .unwrap();
    assert_eq!(summary.solved, 9);
    // 先排无需环境的离线题（2 快 + 1 难），再排需要环境的在线题（2 快 + 1 难）
    assert_eq!(
        *seen_order.lock().unwrap(),
        vec![
            "Q100A", "Q100B", "Q500", "Q200", "Q300", "Q400", "E100", "E200", "E500"
        ]
    );
}

#[tokio::test]
async fn seamless_wave_handoff_starts_wave2_without_waiting_for_slow_wave1_peer() {
    use std::sync::atomic::AtomicBool;

    let dir = tempfile::tempdir().unwrap();
    let fake: FakeCompetition = serde_json::from_value(json!({
        "paper": {
            "id": "seamless-wave",
            "deadline_ms": 60_000,
            "questions": [
                {"id": "FAST", "name": "FAST", "description": "fast", "kind": "demo", "points": 100},
                {"id": "SLOW", "name": "SLOW", "description": "slow", "kind": "demo", "points": 200}
            ]
        },
        "judge_ms": 5,
        "answers": {
            "FAST": "ok-fast",
            "SLOW": "ok-slow"
        },
        "hints": {}
    }))
    .unwrap();
    let platform = Arc::new(FakePlatform::new(fake, None).with_poll_step_ms(5));
    let slow_done = Arc::new(AtomicBool::new(false));
    let fast_wave2_while_slow_active = Arc::new(AtomicBool::new(false));

    struct SeamlessModel {
        id: String,
        wave: usize,
        slow_done: Arc<AtomicBool>,
        fast_wave2_while_slow_active: Arc<AtomicBool>,
    }

    impl Model for SeamlessModel {
        async fn respond(&mut self, _request: Request<'_>) -> Result<Turn, ModelError> {
            if self.id == "SLOW" {
                tokio::time::sleep(Duration::from_millis(250)).await;
                self.slow_done.store(true, Ordering::SeqCst);
                return Ok(Turn::ToolCalls {
                    calls: vec![ToolCall {
                        id: "sub-slow".into(),
                        name: "submit_answer".into(),
                        arguments: json!({"answer": "ok-slow"}),
                    }],
                    text: None,
                });
            }
            if self.wave == 2 && !self.slow_done.load(Ordering::SeqCst) {
                self.fast_wave2_while_slow_active
                    .store(true, Ordering::SeqCst);
            }
            let ans = if self.wave == 1 { "wrong" } else { "ok-fast" };
            Ok(Turn::ToolCalls {
                calls: vec![ToolCall {
                    id: format!("sub-fast-{}", self.wave),
                    name: "submit_answer".into(),
                    arguments: json!({"answer": ans}),
                }],
                text: None,
            })
        }
    }

    struct SeamlessAssembler {
        fast_attempts: Arc<AtomicUsize>,
        slow_done: Arc<AtomicBool>,
        fast_wave2_while_slow_active: Arc<AtomicBool>,
    }

    impl TaskAssembler for SeamlessAssembler {
        type Model = SeamlessModel;
        type LocalTools = Registry<'static>;

        fn assemble(
            &self,
            ctx: &TaskContext<'_>,
        ) -> Result<AssembledTask<Self::Model, Self::LocalTools>, String> {
            let wave = if ctx.question.id == "FAST" {
                self.fast_attempts.fetch_add(1, Ordering::SeqCst) + 1
            } else {
                1
            };
            let reg = Registry::with_allowed_list(&ctx.workspace, ["read_text".into()])
                .map_err(|e| e.to_string())?;
            Ok(AssembledTask {
                model: SeamlessModel {
                    id: ctx.question.id.clone(),
                    wave,
                    slow_done: self.slow_done.clone(),
                    fast_wave2_while_slow_active: self.fast_wave2_while_slow_active.clone(),
                },
                tools: reg,
                system: None,
                goal: ctx.question.description.clone(),
            })
        }
    }

    let cfg = RunnerConfig {
        run_id: "seamless-1".into(),
        database: dir.path().join("state.db"),
        workspace_root: dir.path().join("ws"),
        strategy: Strategy::Ordered,
        max_agents: 2,
        max_execution: 2,
        max_models: 2,
        max_tools: 2,
        max_rounds_per_task: 1,
        task_timeout: Duration::from_secs(10),
        context_bytes: 64 * 1024,
        output_bytes: 8192,
        allow_envs: false,
        max_active_envs: None,
        max_waves: 2,
        hint_budget: 0,
        max_submissions_per_task: 4,
        only_question: None,
        max_tasks: None,
        db_reserve_bytes: None,
    };

    let summary = Runner::execute(
        cfg,
        platform,
        Arc::new(SeamlessAssembler {
            fast_attempts: Arc::new(AtomicUsize::new(0)),
            slow_done: slow_done.clone(),
            fast_wave2_while_slow_active: fast_wave2_while_slow_active.clone(),
        }),
        None,
    )
    .await
    .unwrap();
    assert_eq!(summary.solved, 2);
    assert!(
        fast_wave2_while_slow_active.load(Ordering::SeqCst),
        "Wave 2 should launch immediately in freed slot without waiting for slow Wave 1 task"
    );
}
