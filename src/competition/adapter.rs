//! 离线赛场：题面与判题数据分开，时间均为开赛后的毫秒。
use super::submission::Score;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Question {
    pub id: String,
    pub name: String,
    pub description: String,
    pub kind: String,
    pub points: u32,
    pub difficulty: Option<u8>,
    pub hint_price: Option<u32>,
    #[serde(default)]
    pub requires_env: bool,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Paper {
    pub id: String,
    pub deadline_ms: u64,
    pub questions: Vec<Question>,
}
#[derive(Deserialize, Serialize)]
pub struct Judgment {
    pub id: usize,
    pub question: String,
    pub submitted_ms: u64,
    pub correct: bool,
    key: String,
}
#[derive(Deserialize, Serialize)]
pub struct FakeCompetition {
    paper: Paper,
    judge_ms: u64,
    answers: BTreeMap<String, String>,
    hints: BTreeMap<String, String>,
    #[serde(default)]
    receipts: Vec<Judgment>,
    #[serde(default)]
    bought: BTreeSet<String>,
    #[serde(default)]
    fees: u32,
}

impl FakeCompetition {
    pub fn paper(&self) -> &Paper {
        &self.paper
    }
    pub fn submit(&mut self, q: &str, key: &str, answer: &str, now: u64) -> Option<usize> {
        if let Some(old) = self.receipts.iter().find(|r| r.key == key) {
            return (old.question == q).then_some(old.id);
        }
        if now >= self.paper.deadline_ms {
            return None;
        }
        let correct = self.answers.get(q)? == answer;
        let id = self.receipts.len();
        self.receipts.push(Judgment {
            id,
            question: q.into(),
            submitted_ms: now,
            correct,
            key: key.into(),
        });
        Some(id)
    }

    pub fn judgment(&self, id: usize, now: u64) -> Option<&Judgment> {
        let r = self.receipts.get(id)?;
        (r.submitted_ms.checked_add(self.judge_ms)? <= now).then_some(r)
    }

    pub fn hint(&self, q: &str) -> Option<&str> {
        if !self.bought.contains(q) {
            return None;
        }
        self.hints.get(q).map(String::as_str)
    }

    /// limit 是场次累计授权，不是单次授权。已买过的只查记录。
    pub fn buy_hint(&mut self, q: &str, limit: Option<u32>, now: u64) -> Option<&str> {
        if !self.bought.contains(q) {
            let price = self
                .paper
                .questions
                .iter()
                .find(|e| e.id == q)?
                .hint_price?;
            let total = self.fees.checked_add(price)?;
            if total > limit? || now >= self.paper.deadline_ms {
                return None;
            }
            self.hints.get(q)?;
            self.bought.insert(q.into());
            self.fees = total;
        }
        self.hint(q)
    }

    /// 模拟规则：每题只计首个正确提交，以提交而非收到判题的时间排序。
    pub fn score(&self, now: u64) -> Score {
        let mut score = Score {
            net: -i64::from(self.fees),
            last_correct_ms: None,
        };
        for q in &self.paper.questions {
            let first = self
                .receipts
                .iter()
                .filter_map(|r| self.judgment(r.id, now))
                .filter(|r| r.question == q.id && r.correct)
                .map(|r| r.submitted_ms)
                .min();
            if let Some(time) = first {
                score.net += i64::from(q.points);
                score.last_correct_ms = score.last_correct_ms.max(Some(time));
            }
        }
        score
    }

    pub fn net(&self, now: u64) -> i64 {
        self.score(now).net
    }
}
