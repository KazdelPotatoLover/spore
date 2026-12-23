#![cfg(feature = "console")]
#[path = "../console/drill.rs"]
mod drill;

use spore::{
    agent::{Agent, Task},
    llm::{Model, ModelError, Request, Turn},
    tool::FixtureTools,
};
use std::time::{Duration, Instant};

#[tokio::test(start_paused = true)]
async fn counts_admitted_agents_not_queued_questions_or_model_slots() {
    let rt = drill::runtime();
    let free = rt.available();
    let mut run = std::pin::pin!(drill::run(&rt));
    let mut witnessed = false;
    loop {
        tokio::select! {
            _ = &mut run => break,
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
        let snap = rt.monitor.snapshot();
        let live: Vec<_> = snap.rows.iter().filter(|r| r.ended.is_none()).collect();
        let children = live.iter().filter(|r| r.parent.is_some()).count();
        let models = live.iter().filter(|r| r.phase == "model").count();
        assert_eq!(live.len() + rt.available().agents, 4);
        // 许可移交给等待者后，后者可能尚未被轮询，不能用已占许可推算请求数。
        assert!(models + rt.available().models <= 2);
        if live.len() == 4 && models == 2 && snap.roots == 3 {
            assert_eq!(children, 1);
            assert!(live.iter().any(|r| r.phase == "queued"));
            witnessed = true;
        }
    }
    assert!(witnessed);
    let end = rt.monitor.snapshot();
    assert_eq!(end.tool_calls, 18);
    assert_eq!(
        end.tools.iter().filter(|e| e.name == "fixture_sum").count(),
        10
    );
    assert!(end.tools.iter().all(|e| e.status == "done" && e.round > 0));
    assert_eq!((end.reported, end.tokens), (0, 0));
    assert_eq!(
        (end.completed, end.failed, end.created, end.peak),
        (10, 0, 14, 4)
    );
    for row in &end.rows {
        assert_eq!(row.phase, "done");
        assert!(row.ended.is_some());
        if let Some(parent) = row.parent {
            assert!(
                end.rows
                    .iter()
                    .any(|r| r.id == parent && r.question == row.question)
            );
        }
    }
    assert_eq!(free, rt.available());
}

#[tokio::test(start_paused = true)]
async fn shutdown_releases_parent_and_child() {
    let rt = drill::runtime();
    let initial = rt.available();
    let stop = async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(rt.monitor.snapshot().created, 4);
        assert!(rt.shutdown(Duration::from_secs(2)).await);
    };
    tokio::join!(drill::run(&rt), stop);
    let end = rt.monitor.snapshot();
    assert_eq!((end.created, end.failed), (4, 3));
    assert!(
        end.rows
            .iter()
            .all(|r| r.phase == "cancelled" && r.ended.is_some())
    );
    assert_eq!(rt.available(), initial);
}

struct Retry;
impl Model for Retry {
    async fn respond(&mut self, _: Request<'_>) -> Result<Turn, ModelError> {
        Err(ModelError::Unavailable)
    }
}

#[tokio::test(start_paused = true)]
async fn retries_do_not_create_agents_and_history_is_bounded() {
    let rt = drill::runtime();
    let free = rt.available();
    let task = Task {
        id: "private-id".into(),
        goal: "private-goal".into(),
    };
    for _ in 0..35 {
        let mut agent = Agent::new(&task, 3, Instant::now() + Duration::from_secs(60));
        rt.run(&mut agent, &mut Retry, &mut FixtureTools::default(), |_| {
            false
        })
        .await
        .unwrap();
    }
    let s = rt.monitor.snapshot();
    assert_eq!((s.created, s.failed, s.peak, s.rows.len()), (35, 35, 1, 32));
    assert!(s.rows.iter().all(|r| r.calls == 3 && r.phase == "failed"));
    assert!(!serde_json::to_string(&s).unwrap().contains("private"));
    assert_eq!(free, rt.available());
}

#[tokio::test(start_paused = true)]
async fn expired_or_panicked_agent_exits_exactly_once() {
    struct Broken;
    impl Model for Broken {
        async fn respond(&mut self, _: Request<'_>) -> Result<Turn, ModelError> {
            panic!("模拟模型异常");
        }
    }
    let rt = drill::runtime();
    let free = rt.available();
    let task = Task {
        id: "1".into(),
        goal: "演练".into(),
    };
    for deadline in [Instant::now(), Instant::now() + Duration::from_secs(10)] {
        let mut agent = Agent::new(&task, 1, deadline);
        for _ in 0..2 {
            rt.run(
                &mut agent,
                &mut Broken,
                &mut FixtureTools::default(),
                |_| false,
            )
            .await
            .unwrap();
        }
    }
    let snap = rt.monitor.snapshot();
    assert_eq!((snap.created, snap.failed), (2, 2));
    assert_eq!((snap.rows[0].calls, snap.rows[1].calls), (0, 1));
    assert!(snap.rows.iter().all(|row| row.ended.is_some()));
    assert_eq!(free, rt.available());
}
