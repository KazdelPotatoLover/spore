#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Ready,
    ModelDone,
    ToolsDone,
    Cancel,
}

/// 单任务邮箱只携带固定大小的唤醒凭据。结果仍由对应操作持有。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    pub generation: u64,
    pub operation: u64,
    pub signal: Signal,
}
