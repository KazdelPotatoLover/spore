/// 仅暴露错误类别，不保留服务端正文、URL 或认证信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelError {
    InvalidRequest,
    InvalidFeedback,
    ScriptExhausted,
    Protocol,
    TooLarge,
    ContextLimit,
    Timeout,
    Transport,
    Unauthorized,
    RateLimited,
    Busy,
    Unavailable,
    Rejected,
}

impl From<reqwest::Error> for ModelError {
    fn from(err: reqwest::Error) -> Self {
        if err.is_timeout() {
            return Self::Timeout;
        }
        match err.status().map(|s| s.as_u16()) {
            Some(401 | 403) => Self::Unauthorized,
            Some(413) => Self::ContextLimit,
            Some(429) => Self::RateLimited,
            Some(500..=599) => Self::Unavailable,
            Some(_) => Self::Rejected,
            None => Self::Transport,
        }
    }
}
