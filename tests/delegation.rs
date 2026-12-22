use serde_json::json;
use spore::{
    agent::delegation::{Book, Limits},
    kernel::runtime::Runtime,
    tool::{ToolCall, ToolError},
};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

fn limits() -> Limits {
    Limits {
        tokens: 10_000,
        spent: 2_000,
        in_flight: 1_000,
        active: 2,
        total: 4,
        deadline: Instant::now() + Duration::from_secs(30),
        permissions: vec!["read_text".into()],
    }
}

fn spawn(id: &str, tokens: u64) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: "agent_spawn".into(),
        arguments: json!({
            "goal":"检查格式", "input_refs":["artifact:draft"],"requested_permissions":["read_text"],
            "limits":{"tokens":tokens,"timeout_ms":10000}
        }),
    }
}

#[test]
fn admission_is_atomic_idempotent_and_cannot_nest() {
    let rt = Runtime::new(3, 1, 1, 1).unwrap();
    let mut book = Book::new("a", limits()).unwrap();
    let call = spawn("s1", 3000);
    let (id, job) = book.reserve(&rt, "a", 1, &call).unwrap();
    let job = job.unwrap();
    assert_eq!(job.task.goal, "检查格式");
    assert_eq!(job.input_refs, ["artifact:draft"]);
    assert_eq!(book.available(), 4000);
    assert_eq!(book.reserved(), 3000);
    assert_eq!(rt.available().agents, 2);
    let (same, replay) = book.reserve(&rt, "a", 1, &call).unwrap();
    assert_eq!(id, same);
    assert!(replay.is_none());
    for caller in [&id[..], "foreign"] {
        assert_eq!(
            book.reserve(&rt, caller, 1, &call).err(),
            Some(ToolError::Denied)
        );
    }
    let mut forbidden = spawn("s2", 100);
    forbidden.arguments["requested_permissions"] = json!(["agent_spawn"]);
    assert_eq!(
        book.reserve(&rt, "a", 1, &forbidden).err(),
        Some(ToolError::Denied)
    );
    assert_eq!(
        book.reserve(&rt, "a", 2, &spawn("s3", 4001)).err(),
        Some(ToolError::Budget)
    );
    assert_eq!(rt.available().agents, 2);
    assert_eq!(book.available(), 4000);
}

#[test]
fn concurrent_reservations_cannot_spend_the_same_tokens() {
    let rt = Runtime::new(4, 1, 1, 1).unwrap();
    let book = Arc::new(Mutex::new(Book::new("a", limits()).unwrap()));
    std::thread::scope(|scope| {
        let workers = ["1", "2"].map(|id| {
            let book = &book;
            let rt = &rt;
            scope.spawn(move || book.lock().unwrap().reserve(rt, "a", 1, &spawn(id, 5000)))
        });
        let results = workers.map(|w| w.join().unwrap());
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    });
    assert_eq!(book.lock().unwrap().available(), 2000);
}
#[tokio::test]
async fn no_spare_agent_means_no_child_or_debit() {
    let rt = Runtime::new(1, 1, 1, 1).unwrap();
    let mut parent = Book::new("root", limits()).unwrap();
    let (_, occupied) = parent.reserve(&rt, "root", 1, &spawn("x", 100)).unwrap();
    let mut book = Book::new("a", limits()).unwrap();
    assert_eq!(
        book.reserve(&rt, "a", 1, &spawn("s", 100)).err(),
        Some(ToolError::Budget)
    );
    assert_eq!(book.reserved(), 0);
    assert_eq!(book.available(), 7000);
    drop(occupied);
}
use spore::agent::delegation::Status;

#[test]
fn settlement_is_once_only_and_unknown_usage_stays_reserved() {
    let rt = Runtime::new(4, 1, 1, 1).unwrap();
    let mut book = Book::new("a", limits()).unwrap();
    let (id, job) = book.reserve(&rt, "a", 1, &spawn("s1", 3000)).unwrap();
    assert!(book.subscribe("another", &id).is_err());
    assert!(book.cancel("another", &id).is_err());
    let mut job = job.unwrap();
    book.cancel("a", &id).unwrap();
    assert!(*job.cancel.borrow_and_update());
    assert_eq!(book.available(), 4000);
    assert!(book.settle(&id, Status::Cancelled, 1200, 0));
    assert!(!book.settle(&id, Status::Completed("迟到".into()), 0, 0));
    assert_eq!(book.available(), 5800);
    assert_eq!(book.spent(), 3200);
    assert_eq!(
        *book.subscribe("a", &id).unwrap().borrow(),
        Status::Cancelled
    );
    let (id, _job) = book.reserve(&rt, "a", 2, &spawn("s2", 800)).unwrap();
    assert!(book.settle(&id, Status::Failed, 100, 200));
    assert_eq!((book.available(), book.reserved()), (5500, 200));
    book.close();
    assert!(book.reserve(&rt, "a", 3, &spawn("s3", 100)).is_err());
}
use spore::{
    agent::{Agent, State, delegation::Family},
    llm::{Model, ModelError, Request, Turn},
    tool::{FixtureTools, Tools},
};

struct Parent;
impl Model for Parent {
    async fn respond(&mut self, r: Request<'_>) -> Result<Turn, ModelError> {
        let call = match r.previous.first() {
            None => spawn("start", 3000),
            Some(e) if e.call.name == "agent_spawn" => {
                let child = &e.result.outcome.as_ref().unwrap()["child_id"];
                ToolCall {
                    id: "wait".into(),
                    name: "agent_wait".into(),
                    arguments: json!({"child_id":child}),
                }
            }
            Some(e) => {
                assert_eq!(
                    e.result.outcome.as_ref().unwrap()["status"],
                    json!({"completed":"child-result"})
                );
                return Ok(Turn::Final {
                    text: "parent-result".into(),
                });
            }
        };
        Ok(Turn::ToolCalls {
            calls: vec![call],
            text: None,
        })
    }
}

struct Child;
impl Model for Child {
    async fn respond(&mut self, r: Request<'_>) -> Result<Turn, ModelError> {
        assert_eq!(r.goal, "检查格式");
        assert!(r.tools.is_empty());
        if r.previous.is_empty() {
            return Ok(Turn::ToolCalls {
                text: None,
                calls: vec![spawn("invalid", 100)],
            });
        }
        assert_eq!(r.previous[0].result.outcome, Err(ToolError::Denied));
        Ok(Turn::Final {
            text: "child-result".into(),
        })
    }
}

#[tokio::test]
async fn parent_wait_and_child_finish_with_one_execution_model_and_tool_slot() {
    let rt = Arc::new(Runtime::new(2, 1, 1, 1).unwrap());
    let initial = rt.available();
    let task = spore::agent::Task {
        id: "a".into(),
        goal: "父目标".into(),
    };
    let mut agent = Agent::new(&task, 3, Instant::now() + Duration::from_secs(2));
    let mut family = Family::new(
        rt.clone(),
        Book::new("a", limits()).unwrap(),
        FixtureTools::default(),
        |_| (Child, FixtureTools::default()),
    )
    .unwrap();
    assert_eq!(
        family
            .definitions()
            .iter()
            .filter(|s| s.name.starts_with("agent_"))
            .count(),
        4
    );
    rt.run(&mut agent, &mut Parent, &mut family, |s| {
        s == "parent-result"
    })
    .await
    .unwrap();
    assert_eq!(agent.state(), &State::Completed("parent-result".into()));
    assert_eq!(rt.available(), initial);
}
struct Delayed;
impl Model for Delayed {
    fn billed_tokens(&self) -> Option<u64> {
        Some(1200)
    }
    async fn respond(&mut self, _: Request<'_>) -> Result<Turn, ModelError> {
        tokio::time::sleep(Duration::from_millis(40)).await;
        Ok(Turn::Final { text: "ok".into() })
    }
}

#[tokio::test(start_paused = true)]
async fn timeout_is_not_cancellation_and_late_wait_observes_settlement() {
    let rt = Arc::new(Runtime::new(2, 1, 1, 1).unwrap());
    let mut family = Family::new(
        rt.clone(),
        Book::new("a", limits()).unwrap(),
        FixtureTools::default(),
        |_| (Delayed, FixtureTools::default()),
    )
    .unwrap();
    family.begin_round("a", 1);
    let first = family.invoke(&spawn("s", 3000)).await.outcome.unwrap();
    assert_eq!(
        family.invoke(&spawn("s", 3000)).await.outcome.unwrap(),
        first
    );
    let control = |name: &str| ToolCall {
        id: "c".into(),
        name: name.into(),
        arguments: json!({"child_id":first["child_id"],"timeout_ms":1}),
    };
    assert_eq!(
        family.invoke(&control("agent_wait")).await.outcome,
        Err(ToolError::Timeout)
    );
    assert_eq!(
        family
            .invoke(&control("agent_status"))
            .await
            .outcome
            .unwrap()["status"],
        "running"
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(
        family.invoke(&control("agent_wait")).await.outcome.unwrap()["status"],
        json!({"completed":"ok"})
    );
    assert_eq!(family.available(), 5800);
    family.finish().await;
    assert_eq!(rt.available().agents, 2);
}

#[tokio::test(start_paused = true)]
async fn parent_exit_and_explicit_cancel_return_slots_once() {
    let rt = Arc::new(Runtime::new(3, 1, 1, 1).unwrap());
    let mut family = Family::new(
        rt.clone(),
        Book::new("a", limits()).unwrap(),
        FixtureTools::default(),
        |_| (Delayed, FixtureTools::default()),
    )
    .unwrap();
    family.begin_round("a", 1);
    let first = family.invoke(&spawn("x", 3000)).await.outcome.unwrap();
    let second = family.invoke(&spawn("y", 3000)).await.outcome.unwrap();
    let cancel = ToolCall {
        id: "c".into(),
        name: "agent_cancel".into(),
        arguments: first,
    };
    for _ in 0..2 {
        family.invoke(&cancel).await.outcome.unwrap();
    }
    family.finish().await;
    for args in [cancel.arguments, second] {
        let status = ToolCall {
            id: "c".into(),
            name: "agent_status".into(),
            arguments: args,
        };
        assert_eq!(
            family.invoke(&status).await.outcome.unwrap()["status"],
            "cancelled"
        );
    }
    assert_eq!(rt.available().agents, 3);
    assert_eq!(
        family.invoke(&spawn("z", 100)).await.outcome,
        Err(ToolError::Denied)
    );
}
