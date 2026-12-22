#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Lease {
    pub question: String,
    pub epoch: i64,
}

pub enum Event {
    Opened,
    Stop,
    Timeout,
    /// 平台确认未生效或已关闭，不包括本地超时。
    Closed,
}
