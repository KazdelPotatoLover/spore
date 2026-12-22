//! D02：常规回归跑一批；SPORE_STRESS_SECONDS 指定开发压测时长。
use futures_util::future::join_all;
use spore::{
    agent::{Agent, State, Task},
    environment::{lease::Event, manager::Manager},
    kernel::runtime::Runtime,
    llm::{Model, ModelError, Request, Turn},
    storage::sqlite::Store,
    tool::{ToolCall, registry::Registry},
};
use std::{
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    time::{Duration, Instant},
};

struct Work<'a> {
    runtime: &'a Runtime,
    index: usize,
    start: Instant,
    first: Option<(Duration, usize, usize)>,
}

impl Model for Work<'_> {
    async fn respond(&mut self, req: Request<'_>) -> Result<Turn, ModelError> {
        if req.previous.is_empty() {
            let free = self.runtime.available();
            self.first = Some((self.start.elapsed(), 32 - free.agents, 4 - free.models));
        }
        let ms = if self.index % 4 < 2 { 2 } else { 12 };
        tokio::time::sleep(Duration::from_millis(ms)).await;
        if self.index.is_multiple_of(2) {
            let Some(exchange) = req.previous.first() else {
                return Ok(Turn::ToolCalls {
                    text: None,
                    calls: vec![ToolCall {
                        id: "read".into(),
                        name: "read_text".into(),
                        arguments: serde_json::json!({"path":"large"}),
                    }],
                });
            };
            let value = exchange.result.outcome.as_ref().unwrap();
            assert_eq!(value["truncated"], true);
            assert_eq!(value["text"].as_str().unwrap().len(), 1024);
        }
        Ok(Turn::Final {
            text: "完成".into(),
        })
    }
}

#[tokio::test]
async fn mixed_load_returns_every_permit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("files");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("large"), vec![b'x'; 1 << 20]).unwrap();
    let mut db = Store::open(&dir.path().join("test.db")).unwrap();
    db.start("r", 100, 0, &[]).unwrap();
    let mut env = Manager::new(&mut db, "r");
    assert!(env.reconcile(Some(&Default::default())).unwrap());
    let leases = ["A", "B", "C"].map(|q| {
        let l = env.reserve(q, 0).unwrap().unwrap();
        assert!(env.event(&l, Event::Opened).unwrap());
        l
    });
    let rt = &Runtime::new(32, 4, 4, 2).unwrap();
    let initial = rt.available();
    let tool_peak = AtomicUsize::new(0);
    let allow = |name: &str| {
        tool_peak.fetch_max(2 - rt.available().tools, Relaxed);
        name == "read_text"
    };
    let seconds = std::env::var("SPORE_STRESS_SECONDS").map_or(0, |s| s.parse().unwrap());
    let begin = Instant::now();
    let (mut batches, mut max_wait, mut agents, mut models) = (0, Duration::ZERO, 0, 0);
    loop {
        assert!(env.reserve("D", 1).unwrap().is_none());
        let batch = (0..32).map(|index| {
            let mut tools = Registry::new(&root, &allow).unwrap();
            async move {
                let task = Task {
                    id: index.to_string(),
                    goal: "校验离线样例".into(),
                };
                let start = Instant::now();
                let mut model = Work {
                    runtime: rt,
                    index,
                    start,
                    first: None,
                };
                let mut agent = Agent::new(&task, 2, start + Duration::from_secs(5));
                rt.run(&mut agent, &mut model, &mut tools, |s| s == "完成")
                    .await
                    .unwrap();
                assert!(
                    matches!(agent.state(), State::Completed(_)),
                    "{:?}",
                    agent.state()
                );
                assert_eq!(
                    agent.model_calls(),
                    1 + usize::from(index.is_multiple_of(2))
                );
                model.first.unwrap()
            }
        });
        for (wait, a, m) in join_all(batch).await {
            max_wait = max_wait.max(wait);
            agents = agents.max(a);
            models = models.max(m);
        }
        assert_eq!(rt.available(), initial);
        batches += 1;
        if begin.elapsed().as_secs() >= seconds {
            break;
        }
    }
    for l in leases {
        assert!(env.event(&l, Event::Closed).unwrap());
    }
    assert_eq!(env.occupied().unwrap(), 0);
    assert_eq!((agents, models), (32, 4));
    println!(
        "elapsed_ms={} batches={batches} completed={} models={} reads={} peak_agents={agents} peak_models={models} peak_tools={} max_first_us={} free={:?}",
        begin.elapsed().as_millis(),
        batches * 32,
        batches * 48,
        batches * 16,
        tool_peak.load(Relaxed),
        max_wait.as_micros(),
        rt.available()
    );
}
