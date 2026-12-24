use super::{adapter::Paper, evaluator::priority};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Strategy {
    Ordered,
    Dynamic,
    /// 高低分混排：让低分快题与高分难题交错起步，兼顾快速得分与难题连续攻坚时间。
    Balanced,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub enum Stage {
    Assessing,
    Ready { since: u64 },
    Stalled,
    Expired,
    Submitted(usize),
}

impl Strategy {
    /// 每道题只保留一个状态。直接扫描就绪项，重评不产生失效队列项。
    pub fn next(self, paper: &Paper, stages: &[Stage], now: u64) -> Option<usize> {
        if now >= paper.deadline_ms {
            return None;
        }
        let mut ready = paper
            .questions
            .iter()
            .zip(stages)
            .enumerate()
            .filter_map(|(i, (q, s))| match *s {
                Stage::Ready { since } if since <= now => Some((i, q, since)),
                _ => None,
            });
        match self {
            Self::Ordered => ready.next(),
            Self::Dynamic | Self::Balanced => ready.min_by_key(|(_, q, since)| priority(q, *since)),
        }
        .map(|(i, _, _)| i)
    }
}
