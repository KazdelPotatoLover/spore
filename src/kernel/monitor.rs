//! 仅本地构建。编号来自成功准入的实例，不保存题面、模型输出或工具参数。
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::time::Instant;

#[derive(Clone, Serialize)]
pub struct Row {
    pub id: usize,
    pub parent: Option<usize>,
    pub question: usize,
    pub started: u64,
    pub changed: u64,
    pub ended: Option<u64>,
    pub phase: &'static str,
    pub calls: usize,
}

#[derive(Clone, Default, Serialize)]
pub struct Snapshot {
    pub rows: VecDeque<Row>,
    pub created: usize,
    pub peak: usize,
    pub roots: usize,
    pub completed: usize,
    pub failed: usize,
    pub elapsed: u64,
    pub reported: usize,
    pub tokens: u64,
    pub handoffs: usize,
    pub truncation_retries: usize,
    pub tool_calls: usize,
    pub tools: VecDeque<ToolEvent>,
}

#[derive(Clone, Serialize)]
pub struct ToolEvent {
    pub id: usize,
    pub agent: usize,
    pub round: usize,
    pub name: &'static str,
    pub started: u64,
    pub status: &'static str,
}

#[derive(Clone)]
pub struct Monitor(Arc<Mutex<Snapshot>>, Instant);
impl Default for Monitor {
    fn default() -> Self {
        Self(Arc::default(), Instant::now())
    }
}
struct Active {
    monitor: Monitor,
    id: usize,
    question: usize,
}
tokio::task_local! { static CURRENT: Active; }

impl Monitor {
    pub fn snapshot(&self) -> Snapshot {
        let mut data = self.0.lock().unwrap().clone();
        if data.rows.iter().any(|r| r.ended.is_none()) {
            data.elapsed = self.now();
        }
        data
    }
    fn now(&self) -> u64 {
        self.1.elapsed().as_millis() as u64
    }
    pub(crate) fn track<F: Future>(
        &self,
        work: F,
        parent: Option<(usize, usize)>,
    ) -> impl Future<Output = F::Output> + use<F> {
        let mut data = self.0.lock().unwrap();
        data.created += 1;
        let id = data.created;
        let started = self.now();
        let question = parent.map_or_else(
            || {
                data.roots += 1;
                data.roots
            },
            |p| p.1,
        );
        data.rows.push_back(Row {
            id,
            question,
            parent: parent.map(|p| p.0),
            started,
            changed: started,
            ended: None,
            phase: "ready",
            calls: 0,
        });
        data.peak = data
            .peak
            .max(data.rows.iter().filter(|r| r.ended.is_none()).count());
        CURRENT.scope(
            Active {
                monitor: self.clone(),
                id,
                question,
            },
            work,
        )
    }
}

pub(crate) fn parent() -> Option<(usize, usize)> {
    CURRENT.try_with(|a| (a.id, a.question)).ok()
}

pub(crate) fn handoff() {
    let _ = CURRENT.try_with(|a| a.monitor.0.lock().unwrap().handoffs += 1);
}

pub(crate) fn truncation_retry() {
    let _ = CURRENT.try_with(|a| a.monitor.0.lock().unwrap().truncation_retries += 1);
}

pub(crate) fn usage(tokens: u64) {
    let _ = CURRENT.try_with(|a| {
        let mut data = a.monitor.0.lock().unwrap();
        data.reported += 1;
        data.tokens = data.tokens.saturating_add(tokens);
    });
}

// 取得工具许可后才记录。单题最多 24 轮 × 8 项；不保留模型给出的原始名称或参数。
pub(crate) fn tool_started(name: &'static str) -> Option<usize> {
    CURRENT
        .try_with(|a| {
            let mut data = a.monitor.0.lock().unwrap();
            let round = data.rows.iter().find(|row| row.id == a.id).unwrap().calls;
            data.tool_calls += 1;
            let id = data.tool_calls;
            if data.tools.len() == 192 {
                data.tools.pop_front();
            }
            data.tools.push_back(ToolEvent {
                id,
                agent: a.id,
                round,
                name,
                started: a.monitor.now(),
                status: "running",
            });
            id
        })
        .ok()
}

pub(crate) fn tool_finished(id: usize, ok: bool) {
    let _ = CURRENT.try_with(|a| {
        let mut data = a.monitor.0.lock().unwrap();
        if let Some(event) = data.tools.iter_mut().rev().find(|e| e.id == id) {
            event.status = if ok { "done" } else { "failed" };
        }
    });
}

pub(crate) fn phase(name: &'static str) {
    let _ = CURRENT.try_with(|a| {
        let mut data = a.monitor.0.lock().unwrap();
        let row = data.rows.iter_mut().find(|r| r.id == a.id).unwrap();
        row.phase = name;
        row.changed = a.monitor.now();
        row.calls += usize::from(name == "model");
    });
}

impl Drop for Active {
    fn drop(&mut self) {
        let mut data = self.monitor.0.lock().unwrap();
        data.elapsed = self.monitor.now();
        let elapsed = data.elapsed;
        for event in data
            .tools
            .iter_mut()
            .filter(|e| e.agent == self.id && e.status == "running")
        {
            event.status = "cancelled";
        }
        let row = data.rows.iter_mut().find(|r| r.id == self.id).unwrap();
        row.ended = Some(elapsed);
        row.changed = elapsed;
        if !matches!(row.phase, "done" | "failed" | "cancelled") {
            row.phase = "cancelled";
        }
        if row.parent.is_none() {
            if row.phase == "done" {
                data.completed += 1;
            } else {
                data.failed += 1;
            }
        }
        // 只淘汰已结束的记录，不让历史随场次时长增长。
        if data.rows.iter().filter(|r| r.ended.is_some()).count() > 32 {
            let i = data.rows.iter().position(|r| r.ended.is_some()).unwrap();
            data.rows.remove(i);
        }
    }
}
