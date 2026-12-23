use super::{Book, Job, Status};
use crate::{
    agent::{Agent, State, StopReason},
    kernel::runtime::Runtime,
    llm::Model,
    tool::{ToolCall, ToolDefinition, ToolError, ToolResult, ToolSpec, Tools},
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::OwnedSemaphorePermit;

pub struct Family<T, F> {
    rt: Arc<Runtime>,
    book: Arc<Mutex<Book>>,
    base: T,
    factory: F,
    specs: Vec<ToolSpec>,
    caller: String,
    round: usize,
    child_limits: (usize, u64),
}

static CONTROL: LazyLock<[ToolSpec; 4]> = LazyLock::new(|| {
    [
        ("agent_spawn", "创建直接子任务"),
        ("agent_status", "查询直接子任务"),
        ("agent_wait", "等待直接子任务"),
        ("agent_cancel", "取消直接子任务"),
    ]
    .map(|(name, description)| {
        let parameters = if name == "agent_spawn" {
            let strings = json!({"type":"array","items":{"type":"string"}});
            json!({"type":"object","required":["goal","limits"],"properties":{
                "goal":{"type":"string"},"requested_permissions":strings,
                "input_refs":strings,"skills":strings,
                "limits":{"type":"object","required":["tokens","timeout_ms"],
                    "properties":{"tokens":{"type":"integer"},"timeout_ms":{"type":"integer"}}}
            }})
        } else {
            let mut schema = json!({
                "type":"object", "required":["child_id"],
                "properties":{"child_id":{"type":"string"}}
            });
            if name == "agent_wait" {
                schema["properties"]["timeout_ms"] = json!({"type":"integer"});
            }
            schema
        };
        ToolSpec::new(ToolDefinition {
            name,
            description,
            parameters,
        })
    })
});

impl<T: Tools, F, M, U> Family<T, F>
where
    F: Fn(&Job) -> (M, U) + Sync,
    M: Model + Send + 'static,
    U: Tools + Send + 'static,
{
    pub fn new(rt: Arc<Runtime>, book: Book, base: T, factory: F) -> Result<Self, ToolError> {
        let mut specs = base.definitions().to_vec();
        if specs.iter().any(|s| s.name.starts_with("agent_")) {
            return Err(ToolError::Denied);
        }
        specs.extend_from_slice(&*CONTROL);
        Ok(Self {
            rt,
            book: Arc::new(Mutex::new(book)),
            base,
            factory,
            specs,
            caller: String::new(),
            round: 0,
            child_limits: (24, 1024),
        })
    }

    /// 宿主可进一步限制每个子任务的请求次数（含重试）和单次输出。
    pub fn with_child_limits(mut self, calls: usize, output: u64) -> Result<Self, ToolError> {
        if calls == 0 || output == 0 {
            return Err(ToolError::Budget);
        }
        self.child_limits = (calls.min(24), output.min(1024));
        Ok(self)
    }

    async fn control(&self, call: &ToolCall) -> Result<Value, ToolError> {
        if call.name == "agent_spawn" {
            let (id, job) =
                self.book
                    .lock()
                    .unwrap()
                    .reserve(&self.rt, &self.caller, self.round, call)?;
            if let Some(job) = job {
                let pending = Pending {
                    book: self.book.clone(),
                    id: id.clone(),
                    tokens: job.tokens,
                };
                let (model, tools) = (self.factory)(&job);
                let run = run_child(
                    self.rt.clone(),
                    pending,
                    job,
                    model,
                    tools,
                    self.child_limits,
                );
                #[cfg(feature = "console")]
                let run = self.rt.monitor.track(run, crate::kernel::monitor::parent());
                tokio::spawn(run);
            }
            return Ok(json!({"child_id":id}));
        }
        let id = call.arguments["child_id"]
            .as_str()
            .ok_or(ToolError::InvalidArguments)?;
        let mut rx = self.book.lock().unwrap().subscribe(&self.caller, id)?;
        match call.name.as_str() {
            "agent_cancel" => self.book.lock().unwrap().cancel(&self.caller, id)?,
            "agent_status" => {}
            "agent_wait" => {
                let ms = match call.arguments.get("timeout_ms") {
                    None => 30_000,
                    Some(n) => n.as_u64().ok_or(ToolError::InvalidArguments)?,
                };
                let ready = rx.wait_for(|status| *status != Status::Running);
                if tokio::time::timeout(Duration::from_millis(ms), ready)
                    .await
                    .is_err()
                {
                    return Err(ToolError::Timeout);
                }
            }
            _ => return Err(ToolError::UnknownTool),
        }
        Ok(json!({"child_id":id,"status":*rx.borrow()}))
    }
    pub fn available(&self) -> u64 {
        self.book.lock().unwrap().available()
    }
    pub fn base(&self) -> &T {
        &self.base
    }
}

impl<T: Tools + Send, F, M, U> Tools for Family<T, F>
where
    F: Fn(&Job) -> (M, U) + Sync + Send,
    M: Model + Send + 'static,
    U: Tools + Send + 'static,
{
    fn definitions(&self) -> &[ToolSpec] {
        &self.specs
    }
    fn begin_round(&mut self, task: &str, round: usize) {
        self.caller = task.into();
        self.round = round;
        self.base.begin_round(task, round);
    }
    fn independent(&self, c: &ToolCall) -> bool {
        !c.name.starts_with("agent_") && self.base.independent(c)
    }
    async fn invoke(&self, c: &ToolCall) -> ToolResult {
        if !c.name.starts_with("agent_") {
            return self.base.invoke(c).await;
        }
        ToolResult {
            call_id: c.id.clone(),
            outcome: self.control(c).await,
        }
    }
    async fn invoke_permitted(&self, c: &ToolCall, permit: OwnedSemaphorePermit) -> ToolResult {
        if !c.name.starts_with("agent_") {
            return self.base.invoke_permitted(c, permit).await;
        }
        drop(permit);
        self.invoke(c).await
    }
    async fn finish(&mut self) {
        let pending = {
            let mut book = self.book.lock().unwrap();
            book.close();
            book.children
                .iter()
                .map(|c| c.status.subscribe())
                .collect::<Vec<_>>()
        };
        for mut rx in pending {
            let _ = rx.wait_for(|s| *s != Status::Running).await;
        }
        self.base.finish().await;
    }
}

impl<T, F> Drop for Family<T, F> {
    fn drop(&mut self) {
        if let Ok(mut book) = self.book.lock() {
            book.close();
        }
    }
}

struct Restricted<T>(T, Vec<ToolSpec>);
impl<T: Tools> Tools for Restricted<T> {
    fn definitions(&self) -> &[ToolSpec] {
        &self.1
    }
    async fn invoke(&self, c: &ToolCall) -> ToolResult {
        if c.permitted(|name| self.1.iter().any(|spec| spec.name == name)) {
            self.0.invoke(c).await
        } else {
            ToolResult {
                call_id: c.id.clone(),
                outcome: Err(ToolError::Denied),
            }
        }
    }
    async fn invoke_permitted(&self, c: &ToolCall, slot: OwnedSemaphorePermit) -> ToolResult {
        if c.permitted(|name| self.1.iter().any(|spec| spec.name == name)) {
            self.0.invoke_permitted(c, slot).await
        } else {
            ToolResult {
                call_id: c.id.clone(),
                outcome: Err(ToolError::Denied),
            }
        }
    }
}

#[tokio::test]
async fn child_with_only_find_cannot_search_file_contents() {
    let tmp = tempfile::tempdir().unwrap();
    let tools = crate::tool::registry::Registry::new(tmp.path(), &|_| true).unwrap();
    let specs = tools
        .definitions()
        .iter()
        .filter(|s| s.name == "find")
        .cloned()
        .collect();
    let child = Restricted(tools, specs);
    let mut call = ToolCall {
        id: "q".into(),
        name: "find".into(),
        arguments: json!({"content":"金额"}),
    };
    assert_eq!(child.invoke(&call).await.outcome, Err(ToolError::Denied));
    let slots = Arc::new(tokio::sync::Semaphore::new(1));
    let permit = slots.clone().acquire_owned().await.unwrap();
    assert_eq!(
        child.invoke_permitted(&call, permit).await.outcome,
        Err(ToolError::Denied)
    );
    assert_eq!(slots.available_permits(), 1);
    call.arguments = json!({"pattern":"账单"});
    assert!(child.invoke(&call).await.outcome.is_ok());
}

// 装配或异步任务异常退出也要唤醒等待者，未核对费用不退款。
struct Pending {
    book: Arc<Mutex<Book>>,
    id: String,
    tokens: u64,
}
impl Drop for Pending {
    fn drop(&mut self) {
        if let Ok(mut book) = self.book.lock() {
            book.settle(&self.id, Status::Failed, 0, self.tokens);
        }
    }
}

async fn run_child(
    rt: Arc<Runtime>,
    pending: Pending,
    mut job: Job,
    model: impl Model + Send,
    tools: impl Tools,
    (calls, output_limit): (usize, u64),
) {
    let specs = tools
        .definitions()
        .iter()
        .filter(|s| job.permissions.iter().any(|p| p == s.name))
        .cloned()
        .collect();
    let mut child = Agent::new(&job.task, calls, job.deadline);
    let mut model = Meter {
        inner: model,
        output_limit,
        remaining: job.tokens,
        spent: 0,
        unknown: 0,
    };
    let cancel = async {
        tokio::select! {_=rt.cancelled()=>{},_=job.cancel.wait_for(|stop|*stop)=>{}}
    };
    child
        .run_with(
            &mut model,
            &mut Restricted(tools, specs),
            Instant::now,
            |s| !s.is_empty(),
            cancel,
            &rt.budget,
        )
        .await;
    let status = match child.state() {
        State::Completed(s) => Status::Completed(s.clone()),
        State::Stopped(StopReason::Cancelled) => Status::Cancelled,
        _ => Status::Failed,
    };
    drop(job._slot);
    pending
        .book
        .lock()
        .unwrap()
        .settle(&job.task.id, status, model.spent, model.unknown);
}

struct Meter<M> {
    inner: M,
    output_limit: u64,
    remaining: u64,
    spent: u64,
    unknown: u64,
}

impl<M: Model + Send> Model for Meter<M> {
    fn retry_after(&self) -> Option<Duration> {
        self.inner.retry_after()
    }
    async fn respond(
        &mut self,
        input: crate::llm::Request<'_>,
    ) -> Result<crate::llm::Turn, crate::llm::ModelError> {
        use crate::llm::ModelError;
        // 内部序列化字节作为准入估算，实际结算只用服务回执。
        let estimate =
            crate::agent::context::encoded_len(&input).ok_or(ModelError::InvalidRequest)? as u64;
        if estimate >= self.remaining {
            return Err(ModelError::TooLarge);
        }
        let output = (self.remaining - estimate).min(self.output_limit);
        let reservation = estimate + output;
        self.remaining -= reservation;
        self.unknown += reservation;
        self.inner.set_output_limit(output);
        let reply = self.inner.respond(input).await;
        if let Some(used) = self.inner.billed_tokens() {
            if used > self.remaining + reservation {
                self.unknown += self.remaining;
                self.remaining = 0;
                return Err(ModelError::TooLarge);
            }
            self.unknown -= reservation;
            self.remaining = self.remaining + reservation - used;
            self.spent += used;
        }
        reply
    }
}
