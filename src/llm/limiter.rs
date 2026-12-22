use super::ModelError;
use tokio::sync::{Semaphore, SemaphorePermit};

/// 一个名额至多再排一个等待者，避免独立调用网关时积压无限请求。
pub(super) struct Group {
    active: Semaphore,
    waiting: Semaphore,
}

impl Group {
    pub fn new(count: usize) -> Result<Self, &'static str> {
        if !(1..=Semaphore::MAX_PERMITS).contains(&count) {
            return Err("模型服务组并发上限无效");
        }
        Ok(Self {
            active: Semaphore::new(count),
            waiting: Semaphore::new(count),
        })
    }
    pub async fn acquire(&self) -> Result<SemaphorePermit<'_>, ModelError> {
        if let Ok(slot) = self.active.try_acquire() {
            return Ok(slot);
        }
        let _queued = self.waiting.try_acquire().map_err(|_| ModelError::Busy)?;
        self.active
            .acquire()
            .await
            .map_err(|_| ModelError::Unavailable)
    }
}
