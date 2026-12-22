use super::adapter::Question;
use std::cmp::Reverse;

/// 无历史数据时只分组，不把题分或缺失难度解释为成功率。
pub(super) fn priority(q: &Question, since: u64) -> (u8, Reverse<u32>, u64, &str) {
    let group = match q.difficulty {
        Some(0 | 1) => 0,
        None => 1,
        Some(_) => 2,
    };
    (group, Reverse(q.points), since, &q.id)
}
