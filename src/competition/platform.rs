//! 通用竞赛平台异步接口，将赛题获取、附件、题目环境、提交判题与提示同具体赛事协议解耦。
use super::{
    adapter::{FakeCompetition, Paper},
    submission::Score,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlatformError {
    Unauthorized,
    RateLimited,
    Unavailable,
    InvalidRequest,
    NotFound,
    Unsupported,
    Budget,
    Timeout,
    Io(String),
    Protocol(String),
}

impl std::fmt::Display for PlatformError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for PlatformError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    pub reference: String,
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceInfo {
    pub question_id: String,
    pub external_ref: String,
    pub endpoint: String,
    #[serde(default)]
    pub expires_at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum JudgmentStatus {
    Pending,
    /// 多子目标题目已通过部分校验但尚未全部完成，可继续作答其余子目标。
    PartialAccepted {
        submitted_ms: u64,
        solved_count: u32,
        total_count: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Accepted {
        submitted_ms: u64,
    },
    Rejected {
        #[serde(default)]
        message: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitReceipt {
    pub receipt_id: String,
    pub status: JudgmentStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HintReceipt {
    pub text: String,
    pub cost: u32,
}

/// 赛方平台抽象接口：所有外部操作必须显式返回结果或分类错误，不隐式伪造成功。
pub trait Platform: Send + Sync {
    /// 启动前预检钩子（如连通性/鉴权/网络前置检查），默认直接通过。
    fn preflight(&self) -> impl Future<Output = Result<(), PlatformError>> + Send {
        std::future::ready(Ok(()))
    }

    fn fetch_paper(&self) -> impl Future<Output = Result<Paper, PlatformError>> + Send;

    /// 平台侧若已标记某题全部完成，调度器可直接跳过而不再派发。
    fn is_completed(&self, _question_id: &str) -> bool {
        false
    }

    fn attachments(
        &self,
        _question_id: &str,
    ) -> impl Future<Output = Result<Vec<Attachment>, PlatformError>> + Send {
        std::future::ready(Ok(Vec::new()))
    }

    fn download_attachment(
        &self,
        _question_id: &str,
        _attachment: &Attachment,
        _dest: &Path,
    ) -> impl Future<Output = Result<(), PlatformError>> + Send {
        std::future::ready(Err(PlatformError::Unsupported))
    }

    fn list_instances(
        &self,
    ) -> impl Future<Output = Result<Vec<InstanceInfo>, PlatformError>> + Send {
        std::future::ready(Ok(Vec::new()))
    }

    fn open_instance(
        &self,
        _question_id: &str,
    ) -> impl Future<Output = Result<InstanceInfo, PlatformError>> + Send {
        std::future::ready(Err(PlatformError::Unsupported))
    }

    fn close_instance(
        &self,
        _question_id: &str,
        _external_ref: &str,
    ) -> impl Future<Output = Result<(), PlatformError>> + Send {
        std::future::ready(Err(PlatformError::Unsupported))
    }

    fn submit(
        &self,
        question_id: &str,
        idempotency_key: &str,
        answer: &str,
    ) -> impl Future<Output = Result<SubmitReceipt, PlatformError>> + Send;

    fn poll_judgment(
        &self,
        _receipt_id: &str,
    ) -> impl Future<Output = Result<JudgmentStatus, PlatformError>> + Send {
        std::future::ready(Err(PlatformError::Unsupported))
    }

    fn buy_hint(
        &self,
        _question_id: &str,
        _hint_id: Option<&str>,
    ) -> impl Future<Output = Result<HintReceipt, PlatformError>> + Send {
        std::future::ready(Err(PlatformError::Unsupported))
    }

    fn score(&self) -> impl Future<Output = Result<Option<Score>, PlatformError>> + Send {
        std::future::ready(Ok(None))
    }
}

/// 将离线 `FakeCompetition` 适配为通用 `Platform`，便于端到端回归通用调度器。
pub struct FakePlatform {
    inner: Mutex<FakeCompetition>,
    clock_ms: Mutex<u64>,
    hint_budget: Option<u32>,
    poll_step_ms: u64,
}

impl FakePlatform {
    pub fn new(inner: FakeCompetition, hint_budget: Option<u32>) -> Self {
        Self {
            inner: Mutex::new(inner),
            clock_ms: Mutex::new(0),
            hint_budget,
            poll_step_ms: 0,
        }
    }

    /// 测试辅助：在每次 `poll_judgment` 时推进模拟时钟，便于验证延迟判题路径。
    pub fn with_poll_step_ms(mut self, step_ms: u64) -> Self {
        self.poll_step_ms = step_ms;
        self
    }

    pub fn advance_ms(&self, delta: u64) {
        if let Ok(mut guard) = self.clock_ms.lock() {
            *guard = guard.saturating_add(delta);
        }
    }

    pub fn now_ms(&self) -> u64 {
        self.clock_ms.lock().map(|g| *g).unwrap_or(0)
    }
}

impl Platform for FakePlatform {
    async fn fetch_paper(&self) -> Result<Paper, PlatformError> {
        let guard = self.inner.lock().map_err(|_| PlatformError::Unavailable)?;
        Ok(guard.paper().clone())
    }

    async fn submit(
        &self,
        question_id: &str,
        idempotency_key: &str,
        answer: &str,
    ) -> Result<SubmitReceipt, PlatformError> {
        let now = self.now_ms();
        let mut guard = self.inner.lock().map_err(|_| PlatformError::Unavailable)?;
        let id = guard
            .submit(question_id, idempotency_key, answer, now)
            .ok_or(PlatformError::InvalidRequest)?;
        let status = match guard.judgment(id, now) {
            None => JudgmentStatus::Pending,
            Some(j) if j.correct => JudgmentStatus::Accepted {
                submitted_ms: j.submitted_ms,
            },
            Some(_) => JudgmentStatus::Rejected { message: None },
        };
        Ok(SubmitReceipt {
            receipt_id: id.to_string(),
            status,
        })
    }

    async fn poll_judgment(&self, receipt_id: &str) -> Result<JudgmentStatus, PlatformError> {
        let id: usize = receipt_id
            .parse()
            .map_err(|_| PlatformError::InvalidRequest)?;
        if self.poll_step_ms > 0 {
            self.advance_ms(self.poll_step_ms);
        }
        let now = self.now_ms();
        let guard = self.inner.lock().map_err(|_| PlatformError::Unavailable)?;
        Ok(match guard.judgment(id, now) {
            None => JudgmentStatus::Pending,
            Some(j) if j.correct => JudgmentStatus::Accepted {
                submitted_ms: j.submitted_ms,
            },
            Some(_) => JudgmentStatus::Rejected { message: None },
        })
    }

    async fn buy_hint(
        &self,
        question_id: &str,
        _hint_id: Option<&str>,
    ) -> Result<HintReceipt, PlatformError> {
        let now = self.now_ms();
        let mut guard = self.inner.lock().map_err(|_| PlatformError::Unavailable)?;
        let cost = guard
            .paper()
            .questions
            .iter()
            .find(|q| q.id == question_id)
            .and_then(|q| q.hint_price)
            .unwrap_or(0);
        let text = guard
            .buy_hint(question_id, self.hint_budget, now)
            .ok_or(PlatformError::Budget)?
            .to_owned();
        Ok(HintReceipt { text, cost })
    }

    async fn score(&self) -> Result<Option<Score>, PlatformError> {
        let now = self.now_ms();
        let guard = self.inner.lock().map_err(|_| PlatformError::Unavailable)?;
        Ok(Some(guard.score(now)))
    }
}
