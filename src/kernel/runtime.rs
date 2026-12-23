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
    #[cfg(feature = "console")]
    pub monitor: super::monitor::Monitor,
    pub(crate) budget: Budget,
    max_agents: u32,
    max_tools: u32,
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
            #[cfg(feature = "console")]
            monitor: super::monitor::Monitor::default(),
            budget: Budget::new(agents, execution, models, tools),
            max_agents: agents.try_into().map_err(|_| "存续名额超过可核算上限")?,
            max_tools: tools.try_into().map_err(|_| "工具名额超过可核算上限")?,
            stopping: watch::channel(false).0,
        })
    }
    pub fn available(&self) -> Capacity {
        self.budget.available()
    }

    pub(crate) fn admit(&self) -> Result<tokio::sync::OwnedSemaphorePermit, Admission> {
        if *self.stopping.borrow() {
            return Err(Admission::Closed);
        }
        self.budget
            .agents
            .clone()
            .try_acquire_owned()
            .map_err(|_| Admission::Busy)
    }

    pub(crate) async fn cancelled(&self) {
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

    /// 阻塞操作可能晚于任务结束，必须同时等到实际工具许可归还。
    pub async fn shutdown(&self, grace: Duration) -> bool {
        self.stopping.send_replace(true);
        let drain = async {
            let _agents = self.budget.agents.acquire_many(self.max_agents).await?;
            self.budget.tools.acquire_many(self.max_tools).await
        };
        matches!(tokio::time::timeout(grace, drain).await, Ok(Ok(_)))
    }

    /// 不为超额请求创建等待任务；调用方保留原任务，可稍后重试。
    pub async fn run(
        &self,
        agent: &mut Agent<'_>,
        model: &mut impl Model,
        tools: &mut impl Tools,
        validate: impl Fn(&str) -> bool,
    ) -> Result<(), Admission> {
        let _active = self.admit()?;
        #[cfg(feature = "console")]
        if !matches!(agent.state(), crate::agent::State::Ready) {
            return Ok(());
        }
        let run = agent.run_with(
            model,
            tools,
            Instant::now,
            validate,
            self.cancelled(),
            &self.budget,
        );
        #[cfg(feature = "console")]
        let run = self.monitor.track(run, None);
        run.await;
        Ok(())
    }
}
#[tokio::test(start_paused = true)]
async fn shutdown_waits_for_tools_even_after_agent_exit() {
    let runtime = Runtime::new(1, 1, 1, 1).unwrap();
    let permit = runtime.budget.tools.clone().acquire_owned().await.unwrap();
    assert!(!runtime.shutdown(Duration::from_secs(1)).await);
    drop(permit);
    assert!(runtime.shutdown(Duration::from_secs(1)).await);
}
