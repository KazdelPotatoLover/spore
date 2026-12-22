//! 单根任务的单写入账本。子任务只持有独立目标、授权子集和显式输入引用。
use super::Task;
mod family;
use crate::{
    kernel::runtime::Runtime,
    tool::{ToolCall, ToolError},
};
pub use family::Family;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, watch};

pub struct Limits {
    pub tokens: u64,
    pub spent: u64,
    pub in_flight: u64,
    pub active: usize,
    pub total: usize,
    pub deadline: Instant,
    pub permissions: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spawn {
    goal: String,
    #[serde(default)]
    input_refs: Vec<String>,
    #[serde(default)]
    requested_permissions: Vec<String>,
    #[serde(default)]
    skills: Vec<String>,
    limits: Allocation,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Allocation {
    tokens: u64,
    timeout_ms: u64,
}

pub struct Job {
    pub task: Task,
    pub input_refs: Vec<String>,
    pub skills: Vec<String>,
    pub permissions: Vec<String>,
    pub tokens: u64,
    pub deadline: Instant,
    pub cancel: watch::Receiver<bool>,
    _slot: OwnedSemaphorePermit,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Running,
    Completed(String),
    Cancelled,
    Failed,
}

struct Child {
    id: String,
    round: usize,
    call: String,
    reserved: u64,
    status: watch::Sender<Status>,
    cancel: watch::Sender<bool>,
}

pub struct Book {
    parent: String,
    limits: Limits,
    available: u64,
    children: Vec<Child>,
    closed: bool,
}

impl Book {
    pub fn new(parent: &str, limits: Limits) -> Result<Self, ToolError> {
        let available = limits
            .tokens
            .checked_sub(limits.spent)
            .and_then(|n| n.checked_sub(limits.in_flight))
            .ok_or(ToolError::Budget)?;
        if limits.active == 0 || limits.active > limits.total {
            return Err(ToolError::Budget);
        }
        Ok(Self {
            parent: parent.into(),
            limits,
            available,
            children: vec![],
            closed: false,
        })
    }
    pub fn available(&self) -> u64 {
        self.available
    }

    pub fn reserved(&self) -> u64 {
        self.children.iter().map(|child| child.reserved).sum()
    }

    pub fn spent(&self) -> u64 {
        self.limits.spent
    }

    /// 只有持有执行结果的运行时能结算，取消请求本身不会返还额度。
    pub fn settle(&mut self, id: &str, status: Status, spent: u64, unknown: u64) -> bool {
        let Some(child) = self.children.iter_mut().find(|c| c.id == id) else {
            return false;
        };
        if status == Status::Running
            || *child.status.borrow() != Status::Running
            || spent > child.reserved
            || unknown > child.reserved - spent
        {
            return false;
        }
        self.available += child.reserved - spent - unknown;
        self.limits.spent += spent;
        child.reserved = unknown;
        child.status.send_replace(status);
        true
    }

    /// 同轮同调用只返回原 ID。内核填充的调用者必须是本账本的根执行者。
    pub fn reserve(
        &mut self,
        rt: &Runtime,
        caller: &str,
        round: usize,
        call: &ToolCall,
    ) -> Result<(String, Option<Job>), ToolError> {
        if self.closed || caller != self.parent || call.name != "agent_spawn" {
            return Err(ToolError::Denied);
        }
        if let Some(old) = self
            .children
            .iter()
            .find(|c| c.round == round && c.call == call.id)
        {
            return Ok((old.id.clone(), None));
        }
        let args: Spawn = serde_json::from_value(call.arguments.clone())
            .map_err(|_| ToolError::InvalidArguments)?;
        let Allocation { tokens, timeout_ms } = args.limits;
        if args.goal.trim().is_empty() || timeout_ms == 0 || tokens == 0 {
            return Err(ToolError::InvalidArguments);
        }
        if args.requested_permissions.iter().any(|p| {
            !self.limits.permissions.contains(p)
                || p.starts_with("agent_")
                || matches!(p.as_str(), "submit" | "buy_hint" | "open_environment")
        }) {
            return Err(ToolError::Denied);
        }
        let now = Instant::now();
        if now >= self.limits.deadline
            || tokens > self.available
            || self.children.len() >= self.limits.total
            || self
                .children
                .iter()
                .filter(|c| *c.status.borrow() == Status::Running)
                .count()
                >= self.limits.active
        {
            return Err(ToolError::Budget);
        }
        let deadline = now + Duration::from_millis(timeout_ms).min(self.limits.deadline - now);
        let slot = rt.admit().map_err(|_| ToolError::Budget)?;
        let id = format!("{}/{}", self.parent, self.children.len() + 1);
        let (cancel, rx) = watch::channel(false);
        self.available -= tokens;
        self.children.push(Child {
            id: id.clone(),
            round,
            call: call.id.clone(),
            reserved: tokens,
            status: watch::channel(Status::Running).0,
            cancel,
        });
        let job = Job {
            task: Task {
                id: id.clone(),
                goal: args.goal,
            },
            input_refs: args.input_refs,
            skills: args.skills,
            permissions: args.requested_permissions,
            tokens,
            deadline,
            cancel: rx,
            _slot: slot,
        };
        Ok((id, Some(job)))
    }

    fn lookup(&self, caller: &str, id: &str) -> Result<&Child, ToolError> {
        if caller != self.parent {
            return Err(ToolError::Denied);
        }
        self.children
            .iter()
            .find(|c| c.id == id)
            .ok_or(ToolError::Denied)
    }
    pub fn subscribe(&self, caller: &str, id: &str) -> Result<watch::Receiver<Status>, ToolError> {
        Ok(self.lookup(caller, id)?.status.subscribe())
    }
    pub fn cancel(&self, caller: &str, id: &str) -> Result<(), ToolError> {
        self.lookup(caller, id)?.cancel.send_replace(true);
        Ok(())
    }
    pub fn close(&mut self) {
        self.closed = true;
        for child in &self.children {
            child.cancel.send_replace(true);
        }
    }
}
