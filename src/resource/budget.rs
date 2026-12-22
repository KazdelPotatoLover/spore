use std::sync::Arc;
use tokio::sync::Semaphore;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capacity {
    pub agents: usize,
    pub execution: usize,
    pub models: usize,
    pub tools: usize,
}

pub(crate) struct Budget {
    pub agents: Arc<Semaphore>,
    pub execution: Semaphore,
    pub models: Semaphore,
    pub tools: Arc<Semaphore>,
}

impl Budget {
    pub fn new(agents: usize, execution: usize, models: usize, tools: usize) -> Self {
        Self {
            agents: Arc::new(Semaphore::new(agents)),
            execution: Semaphore::new(execution),
            models: Semaphore::new(models),
            tools: Arc::new(Semaphore::new(tools)),
        }
    }
    pub fn available(&self) -> Capacity {
        Capacity {
            agents: self.agents.available_permits(),
            execution: self.execution.available_permits(),
            models: self.models.available_permits(),
            tools: self.tools.available_permits(),
        }
    }
}
