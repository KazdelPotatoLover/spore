use crate::kernel::event::{Event, Signal};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Ready,
    WaitingModel,
    WaitingTools,
    Finished,
    Cancelled,
}

/// 每个任务一个写入者；同一代至多一个未完成操作（整批工具算一次）。
#[derive(Default)]
pub struct Manager {
    generation: u64,
    operation: u64,
    phase: Phase,
}

impl Manager {
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn event(&self, signal: Signal) -> Event {
        Event {
            generation: self.generation,
            operation: self.operation,
            signal,
        }
    }

    pub fn replace(&mut self) {
        if !matches!(self.phase, Phase::Finished | Phase::Cancelled) {
            self.generation += 1;
            self.phase = Phase::Idle;
        }
    }

    pub fn dispatch(&mut self, wait: Phase) -> Option<Event> {
        if self.phase != Phase::Ready {
            return None;
        }
        let signal = match wait {
            Phase::WaitingModel => Signal::ModelDone,
            Phase::WaitingTools => Signal::ToolsDone,
            _ => return None,
        };
        self.operation += 1;
        self.phase = wait;
        Some(self.event(signal))
    }

    /// 仅返回 true 的事件能推进任务，旧回调无需保存在无限增长的集合里。
    pub fn accept(&mut self, event: Event) -> bool {
        if event.generation != self.generation
            || matches!(self.phase, Phase::Finished | Phase::Cancelled)
        {
            return false;
        }
        if event.signal == Signal::Cancel {
            self.phase = Phase::Cancelled;
            return true;
        }
        if event.operation != self.operation
            || !matches!(
                (self.phase, event.signal),
                (Phase::Idle, Signal::Ready)
                    | (Phase::WaitingModel, Signal::ModelDone)
                    | (Phase::WaitingTools, Signal::ToolsDone)
            )
        {
            return false;
        }
        self.phase = Phase::Ready;
        true
    }

    pub fn finish(&mut self) {
        if self.phase == Phase::Ready {
            self.phase = Phase::Finished;
        }
    }
}
