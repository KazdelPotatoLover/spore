use std::cmp::Reverse;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Score {
    pub net: i64,
    pub last_correct_ms: Option<u64>,
}

impl Score {
    pub fn rank_key(&self) -> (Reverse<i64>, u64) {
        (Reverse(self.net), self.last_correct_ms.unwrap_or(u64::MAX))
    }
}
