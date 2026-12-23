//! 轻量结构化运行事件观测：无前端依赖，面向终端日志、JSONL 归档与赛后复盘。
use serde::Serialize;
use serde_json::Value;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    AgentStart {
        task_id: String,
    },
    ModelDone {
        task_id: String,
        round: usize,
        ok: bool,
        tool_calls: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        billed_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    ToolDone {
        task_id: String,
        round: usize,
        call_id: String,
        tool: String,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        elapsed_ms: u64,
    },
    Candidate {
        task_id: String,
        round: usize,
        accepted: bool,
    },
    AgentEnd {
        task_id: String,
        state: String,
        model_calls: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Competition {
        run_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
        phase: String,
        detail: Value,
    },
}

#[derive(Serialize)]
struct Envelope<'a> {
    ts_ms: u64,
    #[serde(flatten)]
    event: &'a Event,
}

pub trait Observer: Send + Sync {
    fn record(&self, event: Event);
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis().min(u128::from(u64::MAX)) as u64)
}

/// 将事件按行追加写入 JSONL 文件，可选同步输出精简终端摘要到 stderr。
pub struct JsonlObserver {
    writer: Mutex<BufWriter<File>>,
    mirror_stderr: bool,
}

impl JsonlObserver {
    pub fn open(path: &Path, mirror_stderr: bool) -> io::Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            writer: Mutex::new(BufWriter::new(file)),
            mirror_stderr,
        })
    }
}

impl Observer for JsonlObserver {
    fn record(&self, event: Event) {
        let ts_ms = now_ms();
        if let Ok(mut guard) = self.writer.lock() {
            let line = Envelope {
                ts_ms,
                event: &event,
            };
            if serde_json::to_writer(&mut *guard, &line).is_ok() {
                let _ = guard.write_all(b"\n");
                let _ = guard.flush();
            }
        }
        if self.mirror_stderr {
            match &event {
                Event::AgentStart { task_id } => {
                    eprintln!("[spore] task={task_id} start");
                }
                Event::ModelDone {
                    task_id,
                    round,
                    ok,
                    tool_calls,
                    billed_tokens,
                    error,
                } => {
                    let tok = billed_tokens
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "-".into());
                    let err = error.as_deref().unwrap_or("-");
                    eprintln!(
                        "[spore] task={task_id} round={round} model ok={ok} tools={tool_calls} tokens={tok} err={err}"
                    );
                }
                Event::ToolDone {
                    task_id,
                    round,
                    tool,
                    ok,
                    error,
                    elapsed_ms,
                    ..
                } => {
                    let err = error.as_deref().unwrap_or("-");
                    eprintln!(
                        "[spore] task={task_id} round={round} tool={tool} ok={ok} ms={elapsed_ms} err={err}"
                    );
                }
                Event::Candidate {
                    task_id,
                    round,
                    accepted,
                } => {
                    eprintln!("[spore] task={task_id} round={round} candidate accepted={accepted}");
                }
                Event::AgentEnd {
                    task_id,
                    state,
                    model_calls,
                    reason,
                } => {
                    let r = reason.as_deref().unwrap_or("-");
                    eprintln!(
                        "[spore] task={task_id} end state={state} calls={model_calls} reason={r}"
                    );
                }
                Event::Competition {
                    run_id,
                    task_id,
                    phase,
                    detail,
                } => {
                    let task = task_id.as_deref().unwrap_or("-");
                    eprintln!("[spore] run={run_id} task={task} phase={phase} detail={detail}");
                }
            }
        }
    }
}

/// 测试与内存检查用的事件收集器。
#[derive(Default)]
pub struct VecObserver {
    events: Mutex<Vec<Event>>,
}

impl VecObserver {
    pub fn snapshot(&self) -> Vec<Event> {
        self.events.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl Observer for VecObserver {
    fn record(&self, event: Event) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push(event);
        }
    }
}
