use crate::agent::Agent;
use crate::llm::Model;
use crate::resource::budget::{Budget, Capacity};
use crate::tool::Tools;
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, watch};

#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    Busy,
    Closed,
}

pub struct Runtime {
    budget: Budget,
    max_agents: u32,
    stopping: watch::Sender<bool>,
}

impl Runtime {
    pub fn new(
        agents: usize,
        execution: usize,
        models: usize,
        tools: usize,
    ) -> Result<Self, &'static str> {
        if [agents, execution, models, tools]
            .iter()
            .any(|n| !(1..=Semaphore::MAX_PERMITS).contains(n))
        {
            return Err("并发额度必须为正且不超过信号量上限");
        }
        Ok(Self {
            budget: Budget::new(agents, execution, models, tools),
            max_agents: agents.try_into().map_err(|_| "存续名额超过可核算上限")?,
            stopping: watch::channel(false).0,
        })
    }
    pub fn available(&self) -> Capacity {
        self.budget.available()
    }

    async fn cancelled(&self) {
        let mut signal = self.stopping.subscribe();
        let _ = signal.wait_for(|stop| *stop).await;
    }

    /// 准入被拒绝后由调用方选择退避时间，不占用运行时名额。
    pub async fn backoff(&self, duration: Duration) -> bool {
        tokio::select! {
            biased;
            _ = self.cancelled() => false,
            _ = tokio::time::sleep(duration) => true,
        }
    }

    /// 返回 false 表示仍有未归还的存续名额，不能假定已经清理完毕。
    pub async fn shutdown(&self, grace: Duration) -> bool {
        self.stopping.send_replace(true);
        matches!(
            tokio::time::timeout(grace, self.budget.agents.acquire_many(self.max_agents)).await,
            Ok(Ok(_))
        )
    }

    /// 不为超额请求创建等待任务；调用方保留原任务，可稍后重试。
    pub async fn run(
        &self,
        agent: &mut Agent<'_>,
        model: &mut impl Model,
        tools: &mut impl Tools,
        validate: impl Fn(&str) -> bool,
    ) -> Result<(), Admission> {
        if *self.stopping.borrow() {
            return Err(Admission::Closed);
        }
        let _active = self
            .budget
            .agents
            .try_acquire()
            .map_err(|_| Admission::Busy)?;
        agent
            .run_with(
                model,
                tools,
                Instant::now,
                validate,
                self.cancelled(),
                &self.budget,
            )
            .await;
        Ok(())
    }
}
