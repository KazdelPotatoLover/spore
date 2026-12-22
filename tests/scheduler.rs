use spore::kernel::event::{Event, Signal};
use spore::kernel::mailbox::{self, SendError};
use spore::task::manager::{Manager, Phase};
use std::mem::size_of;

#[tokio::test]
async fn item_and_byte_limits_preserve_control_capacity() {
    let size = size_of::<Event>();
    for (items, bytes) in [(1, 4 * size), (4, size)] {
        let (tx, mut rx) = mailbox::channel(items, bytes).unwrap();
        let ready = Manager::default().event(Signal::Ready);
        tx.try_send(ready).unwrap();
        assert_eq!(tx.try_send(ready), Err(SendError::Busy));
        let done = Event {
            signal: Signal::ModelDone,
            ..ready
        };
        let cancel = Event {
            signal: Signal::Cancel,
            ..ready
        };
        tx.try_send(done).unwrap();
        tx.try_send(cancel).unwrap();
        assert_eq!(rx.recv().await, Some(cancel));
        assert_eq!(rx.recv().await, Some(done));
        assert_eq!(rx.recv().await, Some(ready));
        tx.try_send(ready).unwrap();
        drop(rx);
        assert_eq!(tx.try_send(ready), Err(SendError::Closed));
    }
    assert!(mailbox::channel(4, size - 1).is_err());
}

#[tokio::test]
async fn only_the_current_operation_can_become_ready_once() {
    let mut owner = Manager::default();
    let start = owner.event(Signal::Ready);
    assert!(owner.accept(start));
    assert!(!owner.accept(start));
    let done = owner.dispatch(Phase::WaitingModel).unwrap();
    assert!(!owner.accept(Event {
        signal: Signal::ToolsDone,
        ..done
    }));
    let (tx, mut rx) = mailbox::channel(4, 1024).unwrap();
    let send = |tx: mailbox::Sender| async move { tx.try_send(done) };
    let (a, b) = tokio::join!(send(tx.clone()), send(tx.clone()));
    assert!(a.is_ok() || b.is_ok());
    assert!(owner.accept(rx.recv().await.unwrap()));
    assert!(!owner.accept(done));
    let other = owner.dispatch(Phase::WaitingTools).unwrap();
    assert!(!owner.accept(done));
    owner.replace();
    assert!(!owner.accept(other));
    assert!(!owner.accept(Event {
        signal: Signal::Cancel,
        ..other
    }));
    assert!(owner.accept(owner.event(Signal::Cancel)));
    assert!(!owner.accept(owner.event(Signal::Ready)));
    assert_eq!(owner.phase(), Phase::Cancelled);
}
