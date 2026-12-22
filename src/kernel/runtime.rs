use crate::agent::Agent;
use crate::llm::Model;
use crate::resource::budget::{Budget, Capacity};
use crate::tool::Tools;
use std::time::Instant;
use tokio::sync::Semaphore;

#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    Busy,
}

pub struct Runtime {
    budget: Budget,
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
        })
    }
    pub fn available(&self) -> Capacity {
        self.budget.available()
    }

    /// 不为超额请求创建等待任务；调用方保留原任务，可稍后重试。
    pub async fn run(
        &self,
        agent: &mut Agent<'_>,
        model: &mut impl Model,
        tools: &mut impl Tools,
        validate: impl Fn(&str) -> bool,
    ) -> Result<(), Admission> {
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
                std::future::pending(),
                &self.budget,
            )
            .await;
        Ok(())
    }
}
