use super::event::Signal;
use super::mailbox::{self, Mailbox, Sender};
use crate::resource::budget::Budget;
use crate::task::manager::{Manager, Phase};
use tokio::sync::SemaphorePermit;

/// 每个活跃任务只有一个写入者。执行许可仅覆盖两次等待之间的状态推进。
pub(crate) struct Scheduler<'a> {
    budget: &'a Budget,
    slot: Option<SemaphorePermit<'a>>,
    owner: Manager,
    tx: Sender,
    inbox: Mailbox,
}

impl<'a> Scheduler<'a> {
    pub async fn start(budget: &'a Budget) -> Self {
        let (tx, inbox) = mailbox::channel(1, 1024).expect("可容纳一条就绪通知");
        let owner = Manager::default();
        tx.try_send(owner.event(Signal::Ready)).expect("新邮箱为空");
        let mut task = Self {
            budget,
            slot: None,
            owner,
            tx,
            inbox,
        };
        task.resume().await;
        task
    }

    async fn resume(&mut self) {
        while let Some(event) = self.inbox.recv().await {
            if self.owner.accept(event) {
                self.slot = Some(
                    self.budget
                        .execution
                        .acquire()
                        .await
                        .expect("运行时持有执行池"),
                );
                #[cfg(feature = "console")]
                super::monitor::phase("running");
                return;
            }
        }
    }

    pub async fn wait<T>(&mut self, phase: Phase, work: impl Future<Output = T>) -> T {
        let done = self.owner.dispatch(phase).expect("从就绪状态派发");
        self.slot = None;
        tokio::task::yield_now().await;
        let result = work.await;
        #[cfg(feature = "console")]
        super::monitor::phase("ready");
        self.tx.try_send(done).expect("单一操作独占完成位置");
        self.resume().await;
        result
    }
}
