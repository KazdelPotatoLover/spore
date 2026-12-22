use super::event::{Event, Signal};
use std::mem::size_of;
use tokio::sync::mpsc;

#[derive(Clone)]
pub struct Sender {
    ready: mpsc::Sender<Event>,
    done: mpsc::Sender<Event>,
    cancel: mpsc::Sender<Event>,
}

pub struct Mailbox {
    ready: mpsc::Receiver<Event>,
    done: mpsc::Receiver<Event>,
    cancel: mpsc::Receiver<Event>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SendError {
    Busy,
    Closed,
}

/// 普通通知按条数和载荷字节取较小上限。每个执行者另保留一条完成和一条取消。
pub fn channel(items: usize, bytes: usize) -> Result<(Sender, Mailbox), &'static str> {
    let capacity = items.min(bytes / size_of::<Event>());
    if capacity == 0 {
        return Err("邮箱容量不足一条事件");
    }
    let (ready, r) = mpsc::channel(capacity);
    let (done, d) = mpsc::channel(1);
    let (cancel, c) = mpsc::channel(1);
    Ok((
        Sender {
            ready,
            done,
            cancel,
        },
        Mailbox {
            ready: r,
            done: d,
            cancel: c,
        },
    ))
}

impl Sender {
    pub fn try_send(&self, event: Event) -> Result<(), SendError> {
        let queue = match event.signal {
            Signal::Ready => &self.ready,
            Signal::Cancel => &self.cancel,
            Signal::ModelDone | Signal::ToolsDone => &self.done,
        };
        queue.try_send(event).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => SendError::Busy,
            mpsc::error::TrySendError::Closed(_) => SendError::Closed,
        })
    }
}

impl Mailbox {
    pub async fn recv(&mut self) -> Option<Event> {
        tokio::select! {
            biased;
            Some(event) = self.cancel.recv() => Some(event),
            Some(event) = self.done.recv() => Some(event),
            Some(event) = self.ready.recv() => Some(event),
            else => None,
        }
    }
}
