//! 将竞赛平台操作（提交答案、环境租约开关、受限付费提示）安全暴露给 Agent。
use super::platform::{InstanceInfo, JudgmentStatus, Platform};
use crate::environment::{lease::Event as LeaseEvent, lease::Lease, manager::Manager};
use crate::observer::{Event as ObsEvent, Observer};
use crate::storage::sqlite::Store;
use crate::tool::{ToolCall, ToolDefinition, ToolError, ToolResult, ToolSpec, Tools};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

static SUBMIT_SPEC: LazyLock<ToolSpec> = LazyLock::new(|| {
    ToolSpec::new(ToolDefinition {
        name: "submit_answer",
        description: "向竞赛平台提交本题的候选答案并获取判题回执。确认接受后可直接作为最终结果结束本题。",
        parameters: json!({
            "type": "object",
            "properties": {
                "answer": {"type": "string", "minLength": 1, "maxLength": 4096}
            },
            "required": ["answer"],
            "additionalProperties": false
        }),
    })
});

static ENV_OPEN_SPEC: LazyLock<ToolSpec> = LazyLock::new(|| {
    ToolSpec::new(ToolDefinition {
        name: "env_open",
        description: "为当前题目申请并启动独立题目环境（受全场并发租约上限约束）。若已有运行实例则直接返回连接信息。",
        parameters: json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
    })
});

static ENV_CLOSE_SPEC: LazyLock<ToolSpec> = LazyLock::new(|| {
    ToolSpec::new(ToolDefinition {
        name: "env_close",
        description: "关闭当前题目的运行环境并归还租约槽位。完成离线信息采集或无需继续交互时应主动释放。",
        parameters: json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
    })
});

static ENV_STATUS_SPEC: LazyLock<ToolSpec> = LazyLock::new(|| {
    ToolSpec::new(ToolDefinition {
        name: "env_status",
        description: "查看当前题目的环境实例状态与全场环境租约占用情况。",
        parameters: json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
    })
});

static BUY_HINT_SPEC: LazyLock<ToolSpec> = LazyLock::new(|| {
    ToolSpec::new(ToolDefinition {
        name: "buy_hint",
        description: "在已授权的预算内向平台购买本题提示。仅在卡住且确实值得消耗预算时使用。",
        parameters: json!({
            "type": "object",
            "properties": {
                "hint_id": {"type": "string", "minLength": 1, "maxLength": 128}
            },
            "additionalProperties": false
        }),
    })
});

#[derive(Debug, Clone)]
pub struct ActiveInstance {
    pub lease: Lease,
    pub info: InstanceInfo,
}

struct ActiveEntry {
    instance: ActiveInstance,
    _permit: OwnedSemaphorePermit,
}

/// 跨并发任务共享的 SQLite 环境租约协调器，保守维护全场并发环境上限，并支持平滑排队等待空槽。
pub struct LeaseCoordinator {
    store: Arc<Mutex<Store>>,
    run_id: String,
    reconciled: Mutex<bool>,
    max_active_envs: usize,
    env_wait_timeout: Duration,
    env_slots: Arc<Semaphore>,
    active: Mutex<BTreeMap<String, ActiveEntry>>,
    hint_budget: u32,
    hint_spent: Mutex<u32>,
    observer: Option<Arc<dyn Observer>>,
}

impl LeaseCoordinator {
    pub fn new(
        store: Arc<Mutex<Store>>,
        run_id: String,
        hint_budget: u32,
        observer: Option<Arc<dyn Observer>>,
    ) -> Self {
        Self {
            store,
            run_id,
            reconciled: Mutex::new(false),
            max_active_envs: 3,
            env_wait_timeout: Duration::from_secs(30),
            env_slots: Arc::new(Semaphore::new(3)),
            active: Mutex::new(BTreeMap::new()),
            hint_budget,
            hint_spent: Mutex::new(0),
            observer,
        }
    }

    /// 配置同时可开启的在线环境上限（受底层租约表 1–3 硬约束）以及满槽时的最长排队等待时长。
    pub fn with_env_limit(mut self, max_active_envs: usize, wait_timeout: Duration) -> Self {
        let limit = max_active_envs.clamp(1, 3);
        self.max_active_envs = limit;
        self.env_wait_timeout = wait_timeout;
        self.env_slots = Arc::new(Semaphore::new(limit));
        self
    }

    pub fn max_slots(&self) -> usize {
        self.max_active_envs
    }

    /// 启动/恢复前向平台核对现有实例，仅在核对成功后才允许开新环境。
    pub async fn reconcile<P: Platform>(&self, platform: &P) -> Result<bool, String> {
        let instances = platform
            .list_instances()
            .await
            .map_err(|e| format!("核对平台实例失败: {e}"))?;
        let mut store = self.store.lock().map_err(|_| "存储锁异常".to_owned())?;
        let mut mgr = Manager::new(&mut store, &self.run_id);
        let live: BTreeSet<Lease> = if instances.is_empty() {
            BTreeSet::new()
        } else {
            // 若平台已有实例，只有在本地租约表也能匹配时才视为可复用；否则保守拒绝自动开新题。
            let mut matched = BTreeSet::new();
            for inst in &instances {
                let epoch = inst.external_ref.parse::<i64>().unwrap_or(-1);
                matched.insert(Lease {
                    question: inst.question_id.clone(),
                    epoch,
                });
            }
            matched
        };
        let ok = mgr
            .reconcile(Some(&live))
            .map_err(|e| format!("租约核对写库失败: {e}"))?;
        if let Ok(mut guard) = self.reconciled.lock() {
            *guard = ok;
        }
        Ok(ok)
    }

    pub fn occupied(&self) -> u32 {
        self.store
            .lock()
            .ok()
            .and_then(|mut s| Manager::new(&mut s, &self.run_id).occupied().ok())
            .unwrap_or(3)
    }

    pub fn get_active(&self, question_id: &str) -> Option<ActiveInstance> {
        self.active
            .lock()
            .ok()
            .and_then(|m| m.get(question_id).map(|entry| entry.instance.clone()))
    }

    pub async fn open<P: Platform>(
        &self,
        platform: &P,
        question_id: &str,
    ) -> Result<ActiveInstance, String> {
        if let Some(existing) = self.get_active(question_id) {
            return Ok(existing);
        }
        if !self.reconciled.lock().map(|g| *g).unwrap_or(false) {
            return Err("平台实例尚未完成核对，拒绝开启环境".into());
        }
        // 在受限时长内平滑等待在线环境槽位释放，避免高并发下多题同时抢槽产生无意义重调。
        let permit = match tokio::time::timeout(
            self.env_wait_timeout,
            self.env_slots.clone().acquire_owned(),
        )
        .await
        {
            Ok(Ok(permit)) => permit,
            Ok(Err(_)) => return Err("环境槽位协调器已关闭".into()),
            Err(_) => {
                return Err(format!(
                    "环境槽位已满（上限 {}，等待 {}s 超时），建议先离线分析附件或稍后重试",
                    self.max_active_envs,
                    self.env_wait_timeout.as_secs()
                ));
            }
        };
        if let Some(existing) = self.get_active(question_id) {
            drop(permit);
            return Ok(existing);
        }
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis().min(i64::MAX as u128) as i64);
        let lease = {
            let mut store = self.store.lock().map_err(|_| "存储锁异常".to_owned())?;
            let mut mgr = Manager::new_reconciled(&mut store, &self.run_id);
            mgr.reserve(question_id, now_ms)
                .map_err(|e| format!("租约预留失败: {e}"))?
        };
        let Some(lease) = lease else {
            drop(permit);
            return Err(format!(
                "环境槽位已满（上限 {}）或场次已截止",
                self.max_active_envs
            ));
        };
        self.emit(question_id, "lease_reserved", json!({"epoch": lease.epoch}));
        match platform.open_instance(question_id).await {
            Ok(info) => {
                if let Ok(mut store) = self.store.lock() {
                    let mut mgr = Manager::new(&mut store, &self.run_id);
                    let _ = mgr.event(&lease, LeaseEvent::Opened);
                }
                let active = ActiveInstance { lease, info };
                if let Ok(mut map) = self.active.lock() {
                    map.insert(
                        question_id.to_owned(),
                        ActiveEntry {
                            instance: active.clone(),
                            _permit: permit,
                        },
                    );
                }
                self.emit(
                    question_id,
                    "lease_opened",
                    json!({"epoch": active.lease.epoch, "endpoint": active.info.endpoint}),
                );
                Ok(active)
            }
            Err(err) => {
                // 开启失败或超时：超时保守标记 unknown 保持占位；明确拒绝则归还槽位。
                let ev = match err {
                    super::platform::PlatformError::Timeout
                    | super::platform::PlatformError::Unavailable => LeaseEvent::Timeout,
                    _ => LeaseEvent::Closed,
                };
                if matches!(ev, LeaseEvent::Timeout) {
                    permit.forget();
                } else {
                    drop(permit);
                }
                if let Ok(mut store) = self.store.lock() {
                    let mut mgr = Manager::new(&mut store, &self.run_id);
                    let _ = mgr.event(&lease, ev);
                }
                self.emit(
                    question_id,
                    "lease_open_failed",
                    json!({"epoch": lease.epoch, "error": format!("{err:?}")}),
                );
                Err(format!("开启题目环境失败: {err}"))
            }
        }
    }

    pub async fn close<P: Platform>(
        &self,
        platform: &P,
        question_id: &str,
    ) -> Result<bool, String> {
        let Some(active) = self.get_active(question_id) else {
            return Ok(false);
        };
        if let Ok(mut store) = self.store.lock() {
            let mut mgr = Manager::new(&mut store, &self.run_id);
            let _ = mgr.event(&active.lease, LeaseEvent::Stop);
        }
        match platform
            .close_instance(question_id, &active.info.external_ref)
            .await
        {
            Ok(()) => {
                if let Ok(mut store) = self.store.lock() {
                    let mut mgr = Manager::new(&mut store, &self.run_id);
                    let _ = mgr.event(&active.lease, LeaseEvent::Closed);
                }
                if let Ok(mut map) = self.active.lock() {
                    map.remove(question_id);
                }
                self.emit(
                    question_id,
                    "lease_closed",
                    json!({"epoch": active.lease.epoch}),
                );
                Ok(true)
            }
            Err(err) => {
                // 未确认关闭时保守保留占位，绝不擅自归还槽位。
                if let Ok(mut store) = self.store.lock() {
                    let mut mgr = Manager::new(&mut store, &self.run_id);
                    let _ = mgr.event(&active.lease, LeaseEvent::Timeout);
                }
                self.emit(
                    question_id,
                    "lease_close_unknown",
                    json!({"epoch": active.lease.epoch, "error": format!("{err:?}")}),
                );
                Err(format!("关闭题目环境未确认，已保守占位: {err}"))
            }
        }
    }

    pub fn try_spend_hint(&self, max_cost: u32) -> bool {
        let Ok(mut spent) = self.hint_spent.lock() else {
            return false;
        };
        if spent.saturating_add(max_cost) <= self.hint_budget {
            *spent += max_cost;
            true
        } else {
            false
        }
    }

    pub fn hint_budget(&self) -> u32 {
        self.hint_budget
    }

    fn emit(&self, question_id: &str, phase: &str, detail: Value) {
        if let Some(obs) = &self.observer {
            obs.record(ObsEvent::Competition {
                run_id: self.run_id.clone(),
                task_id: Some(question_id.to_owned()),
                phase: phase.to_owned(),
                detail,
            });
        }
    }
}

/// 单题在执行过程中的提交与验证状态，供 Runner 与外部验收器共享。
#[derive(Debug, Default, Clone)]
pub struct SubmissionState {
    pub attempts: usize,
    pub partial_answers: Vec<String>,
    pub accepted_answer: Option<String>,
    pub accepted_ms: Option<u64>,
    pub last_receipt_id: Option<String>,
}

pub struct CompetitionTools<P> {
    platform: Arc<P>,
    leases: Arc<LeaseCoordinator>,
    run_id: String,
    question_id: String,
    allow_env: bool,
    allow_hint: bool,
    max_submissions: usize,
    specs: Vec<ToolSpec>,
    state: Arc<Mutex<SubmissionState>>,
    observer: Option<Arc<dyn Observer>>,
    env_held_rounds: usize,
}

impl<P: Platform> CompetitionTools<P> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        platform: Arc<P>,
        leases: Arc<LeaseCoordinator>,
        run_id: String,
        question_id: String,
        allow_env: bool,
        allow_hint: bool,
        max_submissions: usize,
        observer: Option<Arc<dyn Observer>>,
    ) -> Self {
        let allow_hint = allow_hint && leases.hint_budget() > 0;
        let mut specs = vec![SUBMIT_SPEC.clone()];
        if allow_env {
            specs.push(ENV_OPEN_SPEC.clone());
            specs.push(ENV_CLOSE_SPEC.clone());
            specs.push(ENV_STATUS_SPEC.clone());
        }
        if allow_hint {
            specs.push(BUY_HINT_SPEC.clone());
        }
        Self {
            platform,
            leases,
            run_id,
            question_id,
            allow_env,
            allow_hint,
            max_submissions: max_submissions.max(1),
            specs,
            state: Arc::new(Mutex::new(SubmissionState::default())),
            observer,
            env_held_rounds: 0,
        }
    }

    /// 继承同一题目在前序波次中已经消耗的提交次数，确保跨波次幂等键不冲突且预算守恒。
    pub fn with_prior_submissions(self, attempts: usize) -> Self {
        if let Ok(mut st) = self.state.lock() {
            st.attempts = attempts;
        }
        self
    }

    pub fn state_handle(&self) -> Arc<Mutex<SubmissionState>> {
        self.state.clone()
    }

    async fn dispatch(&self, call: &ToolCall) -> Result<Value, ToolError> {
        if !call.arguments.is_object() {
            return Err(ToolError::InvalidArguments);
        }
        match call.name.as_str() {
            "submit_answer" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    answer: String,
                }
                let args: Args = serde_json::from_value(call.arguments.clone())
                    .map_err(|_| ToolError::InvalidArguments)?;
                let answer = args.answer.trim();
                if answer.is_empty() {
                    return Err(ToolError::InvalidArguments);
                }
                let attempt = {
                    let mut st = self.state.lock().map_err(|_| ToolError::Io)?;
                    if let Some(done) = &st.accepted_answer {
                        return Ok(json!({
                            "status": "already_accepted",
                            "answer": done,
                        }));
                    }
                    if st.attempts >= self.max_submissions {
                        return Err(ToolError::Budget);
                    }
                    st.attempts += 1;
                    st.attempts
                };
                let key = format!("{}:{}:submit-{}", self.run_id, self.question_id, attempt);
                let receipt = self
                    .platform
                    .submit(&self.question_id, &key, answer)
                    .await
                    .map_err(|_| ToolError::ProcessFailed)?;
                let mut status = receipt.status.clone();
                if matches!(status, JudgmentStatus::Pending)
                    && let Ok(polled) = self.platform.poll_judgment(&receipt.receipt_id).await
                {
                    status = polled;
                }
                if let Ok(mut st) = self.state.lock() {
                    st.last_receipt_id = Some(receipt.receipt_id.clone());
                    match &status {
                        JudgmentStatus::Accepted { submitted_ms } => {
                            st.accepted_answer = Some(answer.to_owned());
                            st.accepted_ms = Some(*submitted_ms);
                        }
                        JudgmentStatus::PartialAccepted { .. }
                            if !st.partial_answers.iter().any(|a| a == answer) =>
                        {
                            st.partial_answers.push(answer.to_owned());
                        }
                        _ => {}
                    }
                }
                if let Some(obs) = &self.observer {
                    obs.record(ObsEvent::Competition {
                        run_id: self.run_id.clone(),
                        task_id: Some(self.question_id.clone()),
                        phase: "submit".into(),
                        detail: json!({
                            "attempt": attempt,
                            "receipt_id": receipt.receipt_id,
                            "status": status,
                        }),
                    });
                }
                Ok(json!({
                    "receipt_id": receipt.receipt_id,
                    "attempt": attempt,
                    "remaining_attempts": self.max_submissions.saturating_sub(attempt),
                    "judgment": status,
                }))
            }
            "env_open" if self.allow_env => {
                match self
                    .leases
                    .open(self.platform.as_ref(), &self.question_id)
                    .await
                {
                    Ok(active) => Ok(json!({
                        "status": "running",
                        "epoch": active.lease.epoch,
                        "endpoint": active.info.endpoint,
                        "external_ref": active.info.external_ref,
                        "expires_at_ms": active.info.expires_at_ms,
                    })),
                    Err(reason) => Ok(json!({
                        "status": "unavailable",
                        "reason": reason,
                        "occupied_slots": self.leases.occupied(),
                    })),
                }
            }
            "env_close" if self.allow_env => {
                match self
                    .leases
                    .close(self.platform.as_ref(), &self.question_id)
                    .await
                {
                    Ok(closed) => Ok(json!({
                        "status": if closed { "closed" } else { "not_running" },
                        "occupied_slots": self.leases.occupied(),
                    })),
                    Err(reason) => Ok(json!({
                        "status": "unknown",
                        "reason": reason,
                        "occupied_slots": self.leases.occupied(),
                    })),
                }
            }
            "env_status" if self.allow_env => {
                let current = self.leases.get_active(&self.question_id).map(|a| {
                    json!({
                        "epoch": a.lease.epoch,
                        "endpoint": a.info.endpoint,
                        "external_ref": a.info.external_ref,
                    })
                });
                Ok(json!({
                    "current": current,
                    "occupied_slots": self.leases.occupied(),
                    "max_slots": self.leases.max_slots(),
                }))
            }
            "buy_hint" if self.allow_hint => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    #[serde(default)]
                    hint_id: Option<String>,
                }
                let args: Args = serde_json::from_value(call.arguments.clone())
                    .map_err(|_| ToolError::InvalidArguments)?;
                let receipt = self
                    .platform
                    .buy_hint(&self.question_id, args.hint_id.as_deref())
                    .await
                    .map_err(|_| ToolError::Budget)?;
                if !self.leases.try_spend_hint(receipt.cost) {
                    return Err(ToolError::Budget);
                }
                Ok(json!({
                    "cost": receipt.cost,
                    "hint": receipt.text,
                }))
            }
            _ => Err(ToolError::UnknownTool),
        }
    }
}

impl<P: Platform + 'static> Tools for CompetitionTools<P> {
    fn definitions(&self) -> &[ToolSpec] {
        &self.specs
    }

    fn independent(&self, call: &ToolCall) -> bool {
        call.name == "env_status"
    }

    fn begin_round(&mut self, _task: &str, _round: usize) {
        if self.allow_env && self.leases.get_active(&self.question_id).is_some() {
            self.env_held_rounds = self.env_held_rounds.saturating_add(1);
        } else {
            self.env_held_rounds = 0;
        }
    }

    fn round_advisory(&mut self) -> Option<&'static str> {
        const LEASE_REMINDER_INTERVAL: usize = 15;
        if self.allow_env
            && self.env_held_rounds > 0
            && self.env_held_rounds.is_multiple_of(LEASE_REMINDER_INTERVAL)
            && self.leases.get_active(&self.question_id).is_some()
        {
            Some(
                "环境租约提醒：当前题目已连续占用在线环境较多轮次。若你现在正处于离线代码阅读或本地推算阶段、暂不需要连接目标服务，请先调用 env_close 归还稀缺槽位，等需要实测时再重新 env_open。",
            )
        } else {
            None
        }
    }

    async fn invoke(&self, call: &ToolCall) -> ToolResult {
        ToolResult {
            call_id: call.id.clone(),
            outcome: self.dispatch(call).await,
        }
    }

    async fn finish(&mut self) {
        if self.allow_env && self.leases.get_active(&self.question_id).is_some() {
            let _ = self
                .leases
                .close(self.platform.as_ref(), &self.question_id)
                .await;
        }
    }

    fn completed_answer(&self) -> Option<String> {
        self.state
            .lock()
            .ok()
            .and_then(|st| st.accepted_answer.clone())
    }
}
