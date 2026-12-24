//! 通用无头多题竞赛调度器：统一串联 Runtime、Platform、SQLite 持久化、环境租约与事件观测。
use super::{
    adapter::{Paper, Question},
    platform::Platform,
    strategy::{Stage, Strategy},
    submission::Score,
    tools::{CompetitionTools, LeaseCoordinator, SubmissionState},
};
use crate::agent::{Agent, State, Task};
use crate::kernel::runtime::Runtime;
use crate::llm::Model;
use crate::observer::{Event as ObsEvent, Observer};
use crate::storage::sqlite::{RunSnapshot, Store};
use crate::tool::{Composite, Tools};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::task::JoinSet;

#[derive(Debug, Clone)]
pub struct RunnerConfig {
    pub run_id: String,
    pub database: PathBuf,
    pub workspace_root: PathBuf,
    pub strategy: Strategy,
    pub max_agents: usize,
    pub max_execution: usize,
    pub max_models: usize,
    pub max_tools: usize,
    pub max_rounds_per_task: usize,
    pub task_timeout: Duration,
    pub context_bytes: usize,
    pub output_bytes: usize,
    pub allow_envs: bool,
    pub max_active_envs: Option<usize>,
    pub max_waves: usize,
    pub hint_budget: u32,
    pub max_submissions_per_task: usize,
    pub only_question: Option<String>,
    pub max_tasks: Option<usize>,
    pub db_reserve_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
    pub question_id: String,
    pub name: String,
    pub kind: String,
    pub points: u32,
    pub status: String,
    pub model_calls: usize,
    pub submissions: usize,
    #[serde(default)]
    pub accepted_answer: Option<String>,
    #[serde(default)]
    pub stop_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSummary {
    pub run_id: String,
    pub paper_id: String,
    pub strategy: Strategy,
    pub solved: usize,
    pub total: usize,
    pub score: Option<Score>,
    pub tasks: Vec<TaskRecord>,
}

/// 每题执行上下文，传递给调用方的模型与工具装配工厂。
pub struct TaskContext<'a> {
    pub question: &'a Question,
    pub workspace: PathBuf,
    pub attachments: Vec<PathBuf>,
    pub submission_state: Arc<Mutex<SubmissionState>>,
}

/// 由 `TaskAssembler` 为单题装配好的执行组件。
pub struct AssembledTask<M, T> {
    pub model: M,
    pub tools: T,
    pub system: Option<String>,
    pub goal: String,
}

/// 由调用方提供每题的模型、系统提示词与本地工具集（例如文件/命令/技能/子委派）。
pub trait TaskAssembler: Send + Sync {
    type Model: Model + Send + 'static;
    type LocalTools: Tools + Send + 'static;

    fn assemble(
        &self,
        ctx: &TaskContext<'_>,
    ) -> Result<AssembledTask<Self::Model, Self::LocalTools>, String>;
}

pub struct Runner;

impl Runner {
    /// 只读查询某场次在 SQLite 中的实时快照，支持在无前端终端里边跑边查进度。
    pub fn inspect(database: &Path, run_id: &str) -> Result<RunSnapshot, String> {
        Store::inspect_readonly(database, run_id).map_err(|e| format!("读取运行状态失败: {e}"))
    }

    pub async fn execute<P, A>(
        config: RunnerConfig,
        platform: Arc<P>,
        assembler: Arc<A>,
        observer: Option<Arc<dyn Observer>>,
    ) -> Result<RunSummary, String>
    where
        P: Platform + 'static,
        A: TaskAssembler + 'static,
    {
        platform
            .preflight()
            .await
            .map_err(|e| format!("平台启动预检失败: {e}"))?;
        let paper = platform
            .fetch_paper()
            .await
            .map_err(|e| format!("拉取赛题列表失败: {e}"))?;
        let questions = filter_questions(&paper, config.only_question.as_deref())?;
        if questions.is_empty() {
            return Err("没有可执行的目标题目".into());
        }

        if let Some(parent) = config.database.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建数据库目录失败: {e}"))?;
        }
        std::fs::create_dir_all(&config.workspace_root)
            .map_err(|e| format!("创建工作区目录失败: {e}"))?;

        let mut store = match config.db_reserve_bytes {
            Some(reserve) => Store::open_with_reserve(&config.database, reserve),
            None => Store::open(&config.database),
        }
        .map_err(|e| format!("打开数据库失败: {e}"))?;
        let existed = store
            .run_exists(&config.run_id)
            .map_err(|e| format!("查询场次失败: {e}"))?;
        let now_ms = now_epoch_ms();
        let deadline_ms = now_ms.saturating_add(paper.deadline_ms.min(i64::MAX as u64) as i64);
        let q_ids: Vec<&str> = questions.iter().map(|q| q.id.as_str()).collect();
        if !existed {
            store
                .start(
                    &config.run_id,
                    deadline_ms,
                    i64::from(config.hint_budget),
                    &q_ids,
                )
                .map_err(|e| format!("初始化场次记录失败: {e}"))?;
        } else {
            store
                .ensure_tasks(&config.run_id, &q_ids)
                .map_err(|e| format!("补全任务记录失败: {e}"))?;
        }

        let existing_tasks = store
            .list_tasks(&config.run_id)
            .map_err(|e| format!("读取已有任务状态失败: {e}"))?;
        let mut records: BTreeMap<String, TaskRecord> = BTreeMap::new();
        for (id, state, _rev, progress) in existing_tasks {
            if let Ok(rec) = serde_json::from_str::<TaskRecord>(&progress) {
                records.insert(id, rec);
            } else if state == "completed" {
                records.insert(
                    id.clone(),
                    TaskRecord {
                        question_id: id,
                        name: String::new(),
                        kind: String::new(),
                        points: 0,
                        status: "completed".into(),
                        model_calls: 0,
                        submissions: 0,
                        accepted_answer: None,
                        stop_reason: None,
                    },
                );
            }
        }

        let store = Arc::new(Mutex::new(store));
        let mut lease_coord = LeaseCoordinator::new(
            store.clone(),
            config.run_id.clone(),
            config.hint_budget,
            observer.clone(),
        );
        if let Some(limit) = config.max_active_envs {
            lease_coord = lease_coord.with_env_limit(limit, Duration::from_secs(20));
        }
        let leases = Arc::new(lease_coord);
        if config.allow_envs {
            let reconciled = leases.reconcile(platform.as_ref()).await?;
            if !reconciled {
                return Err("平台已有未对齐的运行实例，已保守中止自动开题".into());
            }
        }

        let runtime = Arc::new(
            Runtime::new(
                config.max_agents,
                config.max_execution,
                config.max_models,
                config.max_tools,
            )
            .map_err(|e| e.to_owned())?,
        );

        if let Some(obs) = &observer {
            obs.record(ObsEvent::Competition {
                run_id: config.run_id.clone(),
                task_id: None,
                phase: "paper_loaded".into(),
                detail: json!({
                    "paper_id": paper.id,
                    "questions": questions.len(),
                    "resumed": existed,
                    "strategy": config.strategy,
                }),
            });
        }

        // 按策略顺序排好待执行题目，限定目标题集并在剩余比赛时间内按多波次推进。
        let mut ordered = order_questions(&paper, &questions, config.strategy);
        if let Some(limit) = config.max_tasks {
            ordered.truncate(limit);
        }
        let run_started = Instant::now();
        let wall_deadline = (paper.deadline_ms >= 5_000)
            .then(|| run_started + Duration::from_millis(paper.deadline_ms));
        let settle_reserve =
            Duration::from_millis(paper.deadline_ms / 40).min(Duration::from_secs(45));
        let max_waves = config.max_waves.max(1);
        let concurrency = config.max_agents.max(1);

        for wave in 1..=max_waves {
            let mut pending: Vec<Question> = ordered
                .iter()
                .filter(|q| {
                    if platform.is_completed(&q.id) {
                        records.entry(q.id.clone()).or_insert_with(|| TaskRecord {
                            question_id: q.id.clone(),
                            name: q.name.clone(),
                            kind: q.kind.clone(),
                            points: q.points,
                            status: "completed".into(),
                            model_calls: 0,
                            submissions: 0,
                            accepted_answer: None,
                            stop_reason: None,
                        });
                        return false;
                    }
                    records.get(&q.id).is_none_or(|r| r.status != "completed")
                })
                .cloned()
                .collect();
            if pending.is_empty() {
                break;
            }
            if wave > 1 {
                if let Some(deadline) = wall_deadline
                    && deadline.saturating_duration_since(Instant::now()) <= settle_reserve
                {
                    break;
                }
                // 续攻波次优先重跑前一轮因轮次/超时中断的在研题目，保留策略内分值序。
                pending.sort_by_key(|q| wave_retry_rank(records.get(&q.id)));
            }
            if let Some(obs) = &observer {
                let remaining_ms = wall_deadline
                    .map(|d| d.saturating_duration_since(Instant::now()).as_millis() as u64);
                obs.record(ObsEvent::Competition {
                    run_id: config.run_id.clone(),
                    task_id: None,
                    phase: "wave_started".into(),
                    detail: json!({
                        "wave": wave,
                        "pending": pending.len(),
                        "remaining_ms": remaining_ms,
                    }),
                });
            }

            let mut set: JoinSet<TaskRecord> = JoinSet::new();
            while !pending.is_empty() || !set.is_empty() {
                while set.len() < concurrency && !pending.is_empty() {
                    if let Some(deadline) = wall_deadline
                        && deadline.saturating_duration_since(Instant::now()) <= settle_reserve
                    {
                        pending.clear();
                        break;
                    }
                    let question = pending.remove(0);
                    let prior = (wave > 1)
                        .then(|| records.get(&question.id).cloned())
                        .flatten();
                    let cfg = config.clone();
                    let plat = platform.clone();
                    let asm = assembler.clone();
                    let rt = runtime.clone();
                    let lease_coord = leases.clone();
                    let db = store.clone();
                    let obs = observer.clone();
                    let effective_hard_deadline =
                        wall_deadline.map(|d| d.checked_sub(settle_reserve).unwrap_or(d));
                    set.spawn(async move {
                        run_one(
                            cfg,
                            plat,
                            asm,
                            rt,
                            lease_coord,
                            db,
                            obs,
                            question,
                            wave,
                            prior,
                            effective_hard_deadline,
                        )
                        .await
                    });
                }
                if let Some(joined) = set.join_next().await {
                    match joined {
                        Ok(rec) => {
                            records.insert(rec.question_id.clone(), rec);
                        }
                        Err(err) => {
                            if let Some(obs) = &observer {
                                obs.record(ObsEvent::Competition {
                                    run_id: config.run_id.clone(),
                                    task_id: None,
                                    phase: "worker_join_error".into(),
                                    detail: json!({"error": err.to_string()}),
                                });
                            }
                        }
                    }
                }
            }
        }

        let _ = runtime.shutdown(Duration::from_secs(5)).await;
        if let Ok(mut db) = store.lock() {
            let _ = db.finish_run(&config.run_id, "completed");
        }
        let score = platform.score().await.ok().flatten();
        let tasks: Vec<TaskRecord> = questions
            .iter()
            .map(|q| {
                records.get(&q.id).cloned().unwrap_or(TaskRecord {
                    question_id: q.id.clone(),
                    name: q.name.clone(),
                    kind: q.kind.clone(),
                    points: q.points,
                    status: "pending".into(),
                    model_calls: 0,
                    submissions: 0,
                    accepted_answer: None,
                    stop_reason: None,
                })
            })
            .collect();
        let solved = tasks.iter().filter(|t| t.status == "completed").count();
        let summary = RunSummary {
            run_id: config.run_id.clone(),
            paper_id: paper.id,
            strategy: config.strategy,
            solved,
            total: tasks.len(),
            score,
            tasks,
        };
        if let Some(obs) = &observer {
            obs.record(ObsEvent::Competition {
                run_id: config.run_id,
                task_id: None,
                phase: "run_completed".into(),
                detail: json!({
                    "solved": summary.solved,
                    "total": summary.total,
                    "score": summary.score,
                }),
            });
        }
        Ok(summary)
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_one<P, A>(
    config: RunnerConfig,
    platform: Arc<P>,
    assembler: Arc<A>,
    runtime: Arc<Runtime>,
    leases: Arc<LeaseCoordinator>,
    store: Arc<Mutex<Store>>,
    observer: Option<Arc<dyn Observer>>,
    question: Question,
    wave: usize,
    prior: Option<TaskRecord>,
    hard_deadline: Option<Instant>,
) -> TaskRecord
where
    P: Platform + 'static,
    A: TaskAssembler + 'static,
{
    let prior_calls = prior.as_ref().map_or(0, |r| r.model_calls);
    let prior_submissions = prior.as_ref().map_or(0, |r| r.submissions);
    let safe_dir = sanitize_id(&question.id);
    let task_ws = config
        .workspace_root
        .join(sanitize_id(&config.run_id))
        .join(&safe_dir);
    if let Err(err) = std::fs::create_dir_all(&task_ws) {
        return fail_record(
            &store,
            &config.run_id,
            &question,
            format!("工作区创建失败: {err}"),
        );
    }

    // 拉取并下载题目附件到任务专属目录。
    let mut downloaded = Vec::new();
    if let Ok(attachments) = platform.attachments(&question.id).await {
        let att_dir = task_ws.join("attachments");
        if !attachments.is_empty() {
            let _ = std::fs::create_dir_all(&att_dir);
        }
        for att in attachments {
            let safe_name = sanitize_filename(&att.name);
            let dest = att_dir.join(safe_name);
            let ready = dest.exists()
                || platform
                    .download_attachment(&question.id, &att, &dest)
                    .await
                    .is_ok();
            if ready {
                downloaded.push(dest);
            }
        }
    }

    let comp_tools = CompetitionTools::new(
        platform.clone(),
        leases.clone(),
        config.run_id.clone(),
        question.id.clone(),
        config.allow_envs,
        config.hint_budget > 0,
        config.max_submissions_per_task,
        observer.clone(),
    )
    .with_prior_submissions(prior_submissions);
    let sub_state = comp_tools.state_handle();

    let ctx = TaskContext {
        question: &question,
        workspace: task_ws.clone(),
        attachments: downloaded,
        submission_state: sub_state.clone(),
    };

    let AssembledTask {
        mut model,
        tools: local_tools,
        system: system_prompt,
        mut goal,
    } = match assembler.assemble(&ctx) {
        Ok(parts) => parts,
        Err(reason) => return fail_record(&store, &config.run_id, &question, reason),
    };
    if let Some(prev) = prior.as_ref().filter(|_| wave > 1) {
        if prev
            .stop_reason
            .as_deref()
            .is_some_and(|r| r.contains("Protocol"))
        {
            let _ = model.bump_output_limit();
        }
        goal.push_str(&build_wave_handoff(wave, prev, &task_ws));
    }

    let mut tools = match Composite::new(local_tools, comp_tools) {
        Ok(c) => c,
        Err(err) => {
            return fail_record(
                &store,
                &config.run_id,
                &question,
                format!("工具装配冲突: {err:?}"),
            );
        }
    };

    let (wave_rounds, wave_timeout) =
        wave_budgets(config.max_rounds_per_task, config.task_timeout, wave);
    let now = Instant::now();
    let task_deadline = match hard_deadline {
        Some(limit) => (now + wave_timeout).min(limit),
        None => now + wave_timeout,
    };

    let task = Task {
        id: question.id.clone(),
        goal,
    };
    let mut agent = Agent::new(&task, wave_rounds, task_deadline);
    agent.context_window(config.context_bytes, |_| None);
    agent.set_output_limit(config.output_bytes);
    agent.set_truncation_retries(3);
    if let Some(sys) = system_prompt {
        agent.set_system(sys);
    }
    let digest = Arc::new(WaveDigestObserver::new(observer.clone()));
    agent.set_observer(digest.clone());

    let running_record = TaskRecord {
        question_id: question.id.clone(),
        name: question.name.clone(),
        kind: question.kind.clone(),
        points: question.points,
        status: "running".into(),
        model_calls: prior_calls,
        submissions: prior_submissions,
        accepted_answer: None,
        stop_reason: None,
    };
    persist_record(&store, &config.run_id, "running", &running_record);

    let validator_state = sub_state.clone();
    // 只要平台已确认 Accepted，任意非空终态均通过（且 `tools.completed_answer()` 会在提交当轮直接结题）。
    let run_res = runtime
        .run(&mut agent, &mut model, &mut tools, move |candidate| {
            !candidate.trim().is_empty()
                && validator_state
                    .lock()
                    .ok()
                    .is_some_and(|st| st.accepted_answer.is_some())
        })
        .await;

    let snap = sub_state.lock().map(|g| g.clone()).unwrap_or_default();
    let (status, stop_reason) = if snap.accepted_answer.is_some() {
        ("completed".to_owned(), None)
    } else if let Err(adm) = run_res {
        ("failed".to_owned(), Some(format!("Admission({adm:?})")))
    } else {
        match agent.state() {
            State::Completed(_) => ("completed".to_owned(), None),
            State::Stopped(reason) => ("stopped".to_owned(), Some(format!("{reason:?}"))),
            other => ("failed".to_owned(), Some(format!("{other:?}"))),
        }
    };

    let final_record = TaskRecord {
        question_id: question.id.clone(),
        name: question.name.clone(),
        kind: question.kind.clone(),
        points: question.points,
        status: status.clone(),
        model_calls: prior_calls.saturating_add(agent.model_calls()),
        submissions: snap.attempts,
        accepted_answer: snap.accepted_answer,
        stop_reason,
    };
    if status != "completed" {
        save_wave_digest(
            &task_ws,
            wave,
            &final_record,
            agent.model_calls(),
            &digest.snapshot(),
        );
    }
    let db_state = if status == "completed" {
        "completed"
    } else {
        "failed"
    };
    persist_record(&store, &config.run_id, db_state, &final_record);
    final_record
}

fn persist_record(store: &Arc<Mutex<Store>>, run_id: &str, db_state: &str, record: &TaskRecord) {
    if let (Ok(mut db), Ok(json)) = (store.lock(), serde_json::to_string(record)) {
        let _ = db.save_task_state(run_id, &record.question_id, db_state, &json);
    }
}

fn fail_record(
    store: &Arc<Mutex<Store>>,
    run_id: &str,
    question: &Question,
    reason: String,
) -> TaskRecord {
    let rec = TaskRecord {
        question_id: question.id.clone(),
        name: question.name.clone(),
        kind: question.kind.clone(),
        points: question.points,
        status: "failed".into(),
        model_calls: 0,
        submissions: 0,
        accepted_answer: None,
        stop_reason: Some(reason),
    };
    persist_record(store, run_id, "failed", &rec);
    rec
}

fn filter_questions(paper: &Paper, only: Option<&str>) -> Result<Vec<Question>, String> {
    Ok(paper
        .questions
        .iter()
        .filter(|q| only.is_none_or(|target| target == q.id))
        .cloned()
        .collect())
}

fn order_questions(paper: &Paper, subset: &[Question], strategy: Strategy) -> Vec<Question> {
    let sub_paper = Paper {
        id: paper.id.clone(),
        deadline_ms: paper.deadline_ms.max(1),
        questions: subset.to_vec(),
    };
    let mut stages = vec![Stage::Ready { since: 0 }; sub_paper.questions.len()];
    let mut ordered = Vec::with_capacity(sub_paper.questions.len());
    while let Some(idx) = strategy.next(&sub_paper, &stages, 0) {
        stages[idx] = Stage::Submitted(idx);
        ordered.push(sub_paper.questions[idx].clone());
    }
    ordered
}

fn sanitize_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "task".into()
    } else {
        cleaned
    }
}

fn sanitize_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("attachment.bin");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned.starts_with('.') {
        "attachment.bin".into()
    } else {
        cleaned
    }
}

fn wave_budgets(base_rounds: usize, base_timeout: Duration, wave: usize) -> (usize, Duration) {
    match wave {
        0 | 1 => (base_rounds, base_timeout),
        2 => (
            base_rounds
                .saturating_mul(3)
                .div_ceil(2)
                .min(96)
                .max(base_rounds),
            base_timeout.saturating_mul(4) / 3,
        ),
        _ => (
            base_rounds.saturating_mul(2).min(120).max(base_rounds),
            base_timeout.saturating_mul(3) / 2,
        ),
    }
}

fn wave_retry_rank(prior: Option<&TaskRecord>) -> u8 {
    let Some(reason) = prior.and_then(|r| r.stop_reason.as_deref()) else {
        return 3;
    };
    if reason.contains("RoundLimit") || reason.contains("Deadline") {
        0
    } else if reason.contains("Protocol") || reason.contains("NoProgress") {
        1
    } else {
        2
    }
}

fn list_workspace_artifacts(workspace: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let Ok(entries) = std::fs::read_dir(workspace) else {
        return names;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "attachments" || name == ".spore_outputs" || name.starts_with('.') {
            continue;
        }
        names.push(name);
    }
    names.sort();
    names.truncate(20);
    names
}

#[derive(Default, Clone)]
struct WaveDigest {
    tools: BTreeMap<String, (usize, usize)>,
    truncations: usize,
    exec_timeouts: usize,
    path_denials: usize,
}

struct WaveDigestObserver {
    inner: Option<Arc<dyn Observer>>,
    digest: Mutex<WaveDigest>,
}

impl WaveDigestObserver {
    fn new(inner: Option<Arc<dyn Observer>>) -> Self {
        Self {
            inner,
            digest: Mutex::new(WaveDigest::default()),
        }
    }

    fn snapshot(&self) -> WaveDigest {
        self.digest.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl Observer for WaveDigestObserver {
    fn record(&self, event: ObsEvent) {
        if let Ok(mut d) = self.digest.lock() {
            match &event {
                ObsEvent::ModelDone {
                    ok: false,
                    error: Some(err),
                    ..
                } if err.contains("Protocol") => {
                    d.truncations += 1;
                }
                ObsEvent::ToolDone {
                    tool, ok, error, ..
                } => {
                    let entry = d.tools.entry(tool.clone()).or_default();
                    if *ok {
                        entry.0 += 1;
                    } else {
                        entry.1 += 1;
                        if let Some(err) = error {
                            if tool == "exec" && err.contains("Timeout") {
                                d.exec_timeouts += 1;
                            }
                            if err.contains("Denied") {
                                d.path_denials += 1;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(inner) = &self.inner {
            inner.record(event);
        }
    }
}

fn save_wave_digest(
    workspace: &Path,
    wave: usize,
    record: &TaskRecord,
    wave_calls: usize,
    digest: &WaveDigest,
) {
    let reason = record.stop_reason.as_deref().unwrap_or("Unknown");
    let tools_summary = if digest.tools.is_empty() {
        "无".to_owned()
    } else {
        digest
            .tools
            .iter()
            .map(|(name, (ok, err))| {
                if *err > 0 {
                    format!("{name}:{ok}成功/{err}失败")
                } else {
                    format!("{name}:{ok}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut flags = Vec::new();
    if digest.truncations > 0 {
        flags.push(format!("输出截断{}次", digest.truncations));
    }
    if digest.exec_timeouts > 0 {
        flags.push(format!("命令超时{}次", digest.exec_timeouts));
    }
    if digest.path_denials > 0 {
        flags.push(format!("路径被拒{}次", digest.path_denials));
    }
    let flags_note = if flags.is_empty() {
        String::new()
    } else {
        format!("；异常信号: {}", flags.join("，"))
    };
    let line = format!(
        "Wave {wave}: stop={reason}, calls={wave_calls}(累计{}), submits={}, 工具统计=[{tools_summary}]{flags_note}\n",
        record.model_calls, record.submissions
    );
    let path = workspace.join(".spore_handoff.txt");
    let mut content = std::fs::read_to_string(&path).unwrap_or_default();
    content.push_str(&line);
    let trimmed = tail_utf8(&content, 2400);
    let _ = std::fs::write(path, trimmed);
}

fn tail_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

fn head_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn read_progress_note(workspace: &Path) -> Option<(String, String)> {
    for name in ["PROGRESS.md", "NOTES.md", "handoff.md"] {
        let path = workspace.join(name);
        if let Ok(raw) = std::fs::read_to_string(&path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some((name.to_owned(), head_utf8(trimmed, 1400).to_owned()));
            }
        }
    }
    None
}

fn build_wave_handoff(wave: usize, prior: &TaskRecord, workspace: &Path) -> String {
    let reason = prior.stop_reason.as_deref().unwrap_or("Unknown");
    let artifacts = list_workspace_artifacts(workspace);
    let artifact_note = if artifacts.is_empty() {
        "暂无额外产物（仅有初始附件）".to_owned()
    } else {
        artifacts.join(", ")
    };
    let mut note = format!(
        "\n\n[第 {wave} 轮接力续攻]\n\
         - 上一轮未完成（停止原因: {reason}，累计调用模型 {} 次，累计提交 {} 次）。\n\
         - 工作区已有自建文件: {artifact_note}。",
        prior.model_calls, prior.submissions
    );
    if let Ok(history) = std::fs::read_to_string(workspace.join(".spore_handoff.txt")) {
        let trimmed = history.trim();
        if !trimmed.is_empty() {
            note.push_str("\n- 前序波次结构化记录:\n");
            note.push_str(tail_utf8(trimmed, 1200));
        }
    }
    if let Some((file, excerpt)) = read_progress_note(workspace) {
        note.push_str(&format!("\n- 前序进度笔记 ({file}):\n{excerpt}"));
    }
    if wave >= 3 {
        note.push_str(
            "\n- 强制换思路要求：本题已历经前序多轮仍未突破，严禁继续沿用已证伪或反复超时的旧路径！请先用 1–2 轮诊断已有脚本的根本卡点，随后切换不同的求解方法、数学建模或更高效的实现方式（如必要时用 C/C++ 编译执行替代慢速解释脚本）。",
        );
    } else {
        note.push_str(
            "\n- 请先快速检查工作区已有脚本或笔记以复用已验证结论，不要重复上一轮陷入停滞的旧路径；若中途探索复杂，可随时将关键发现与排除路径写入 `PROGRESS.md` 供后续波次复用。",
        );
    }
    if reason.contains("Protocol") {
        note.push_str(
            "\n- 上一轮因单轮输出过长被截断（本轮已自动提高单次输出上限）：仍请严禁长篇纯文本推导，先写 30 行以内的小脚本验证核心关系再逐步组装完整方案。",
        );
    }
    note
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis().min(i64::MAX as u128) as i64)
}
