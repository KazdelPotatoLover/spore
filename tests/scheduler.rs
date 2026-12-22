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
use spore::agent::{Agent, State, StopReason, Task};
use spore::kernel::runtime::{Admission, Runtime};
use spore::llm::{Model, ModelError, Request, Turn};
use spore::tool::FixtureTools;
use std::time::{Duration, Instant};

struct Answer(u64);
impl Model for Answer {
    async fn respond(&mut self, _: Request<'_>) -> Result<Turn, ModelError> {
        tokio::time::sleep(Duration::from_millis(self.0)).await;
        Ok(Turn::Final { text: "ok".into() })
    }
}

#[tokio::test(start_paused = true)]
async fn waiting_releases_execution_and_overload_recovers() {
    let rt = Runtime::new(2, 1, 2, 1).unwrap();
    let initial = rt.available();
    let task = |id: &str| Task {
        id: id.into(),
        goal: "测试".into(),
    };
    let (a, b, c) = (task("a"), task("b"), task("c"));
    let until = Instant::now() + Duration::from_secs(2);
    let mut slow = Agent::new(&a, 1, until);
    let mut fast = Agent::new(&b, 1, until);
    let mut extra = Agent::new(&c, 1, until);
    let mut slow_model = Answer(500);
    let mut fast_model = Answer(20);
    let mut tools = FixtureTools::default();
    let mut tools2 = FixtureTools::default();
    let hold = rt.run(&mut slow, &mut slow_model, &mut tools, |_| true);
    let quick = rt.run(&mut fast, &mut fast_model, &mut tools2, |_| true);
    let check = async {
        tokio::time::sleep(Duration::from_millis(1)).await;
        let free = rt.available();
        assert_eq!(
            (free.agents, free.execution, free.models, free.tools),
            (0, 1, 0, 1)
        );
        assert_eq!(
            rt.run(
                &mut extra,
                &mut Answer(1),
                &mut FixtureTools::default(),
                |_| true
            )
            .await,
            Err(Admission::Busy)
        );
        assert_eq!(extra.model_calls(), 0);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(rt.available().agents, 1);
        rt.run(
            &mut extra,
            &mut Answer(1),
            &mut FixtureTools::default(),
            |_| true,
        )
        .await
        .unwrap();
    };
    let (x, y, _) = tokio::join!(hold, quick, check);
    x.unwrap();
    y.unwrap();
    for agent in [slow, fast, extra] {
        assert_eq!(agent.state(), &State::Completed("ok".into()));
    }
    assert_eq!(rt.available(), initial);
}
use spore::config::Fixture;
use spore::tool::{ToolCall, ToolResult, ToolSpec, Tools};

struct SlowTools(FixtureTools);
impl Tools for SlowTools {
    fn definitions(&self) -> &[ToolSpec] {
        self.0.definitions()
    }
    async fn invoke(&self, call: &ToolCall) -> ToolResult {
        tokio::time::sleep(Duration::from_millis(200)).await;
        self.0.invoke(call).await
    }
}

#[tokio::test(start_paused = true)]
async fn tool_wait_does_not_reserve_a_model_or_execution_slot() {
    let rt = Runtime::new(2, 1, 1, 1).unwrap();
    let initial = rt.available();
    let f = Fixture::read(&include_bytes!("fixtures/sum_once.json")[..]).unwrap();
    let allowed = FixtureTools::default();
    let mut slow = SlowTools(FixtureTools::default());
    let mut model = f.model(&allowed);
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut agent = Agent::new(&f.task, 2, deadline);
    let hold = rt.run(&mut agent, &mut model, &mut slow, |s| s == "42");
    let check = async {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let free = rt.available();
        assert_eq!((free.tools, free.execution, free.models), (0, 1, 1));
        let task = Task {
            id: "b".into(),
            goal: "直接回答".into(),
        };
        let mut quick = Agent::new(&task, 1, deadline);
        rt.run(
            &mut quick,
            &mut Answer(1),
            &mut FixtureTools::default(),
            |_| true,
        )
        .await
        .unwrap();
        assert_eq!(quick.state(), &State::Completed("ok".into()));
        assert_eq!(rt.available().tools, 0);
    };
    let (result, ()) = tokio::join!(hold, check);
    result.unwrap();
    assert_eq!(agent.state(), &State::Completed("42".into()));
    assert_eq!(rt.available(), initial);
}
struct Broken;
impl Tools for Broken {
    fn definitions(&self) -> &[ToolSpec] {
        &[]
    }
    async fn invoke(&self, _: &ToolCall) -> ToolResult {
        panic!("注入工具异常")
    }
}

#[tokio::test(start_paused = true)]
async fn isolated_failure_and_shutdown_stop_waits_and_return_permits() {
    let rt = Runtime::new(2, 1, 1, 1).unwrap();
    let free = rt.available();
    let f = Fixture::read(&include_bytes!("fixtures/sum_once.json")[..]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut a = Agent::new(&f.task, 2, deadline);
    let mut model = spore::llm::FakeModel::new(&f.task.goal, &[], &f.model_turns, Ok(42.into()));
    rt.run(&mut a, &mut model, &mut Broken, |_| false)
        .await
        .unwrap();
    assert_eq!(a.state(), &State::Stopped(StopReason::WorkerFailed));
    assert_eq!(rt.available(), free);

    let mut b = Agent::new(&f.task, 1, deadline);
    let mut slow = Answer(500);
    let mut tools = FixtureTools::default();
    let waiting = rt.run(&mut b, &mut slow, &mut tools, |_| true);
    let shutdown = async {
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(rt.available().models, 0);
        assert!(rt.shutdown(Duration::from_millis(50)).await);
    };
    let (run, backoff, ()) = tokio::join!(waiting, rt.backoff(Duration::from_secs(1)), shutdown);
    run.unwrap();
    assert!(!backoff);
    assert_eq!(b.state(), &State::Stopped(StopReason::Cancelled));
    assert!(!b.complete_batch(1, vec![]));
    assert_eq!(rt.available(), free);
    assert_eq!(
        rt.run(&mut b, &mut slow, &mut tools, |_| true).await,
        Err(Admission::Closed)
    );
}
