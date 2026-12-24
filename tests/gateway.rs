use spore::{
    agent::{Agent, State, Task},
    config::Models,
    llm::{Model, ModelError, Request, Turn, gateway::Gateway},
    tool::FixtureTools,
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone)]
struct Probe {
    name: &'static str,
    calls: Arc<AtomicUsize>,
}
impl Model for Probe {
    async fn respond(&mut self, _: Request<'_>) -> Result<Turn, ModelError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(20)).await;
        Ok(Turn::Final {
            text: self.name.into(),
        })
    }
}
const CONFIG: &str = r#"
mode = "multi"
default = "a"
allowed = ["a","b"]
[stages]
review = "b"
[providers.a]
quota_group = "shared"
[providers.b]
quota_group = "shared"
"#;

fn clients(calls: &Arc<AtomicUsize>) -> BTreeMap<String, Probe> {
    ["a", "b"]
        .into_iter()
        .map(|name| {
            (
                name.into(),
                Probe {
                    name,
                    calls: calls.clone(),
                },
            )
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn route_does_not_multiply_shared_capacity() {
    let config: Models = toml::from_str(CONFIG).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let gateway = Gateway::new(config, clients(&calls), [("shared".into(), 1)].into()).unwrap();
    let a = gateway.route("solve");
    let b = gateway.route("review");
    let task = Task {
        id: "one".into(),
        goal: "测试".into(),
    };
    let task = &task;
    let execute = |mut model| async move {
        let mut agent = Agent::new(task, 1, Instant::now() + Duration::from_secs(1));
        agent
            .run(
                &mut model,
                &mut FixtureTools::default(),
                Instant::now,
                |_| true,
            )
            .await;
        agent
    };
    let check = async {
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    };
    let (first, second, ()) = tokio::join!(execute(a), execute(b), check);
    assert_eq!(first.state(), &State::Completed("a".into()));
    assert_eq!(second.state(), &State::Completed("b".into()));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn invalid_stage_or_group_is_not_silently_replaced() {
    let calls = Arc::new(AtomicUsize::new(0));
    for invalid in [
        CONFIG.replace("multi", "single"),
        CONFIG.replace("review = \"b\"", "review = \"missing\""),
        CONFIG.replace("shared", "other"),
    ] {
        let config: Models = toml::from_str(&invalid).unwrap();
        assert!(Gateway::new(config, clients(&calls), [("shared".into(), 1)].into()).is_err());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}
#[tokio::test(start_paused = true)]
async fn full_group_queue_refuses_an_extra_request_and_recovers() {
    let calls = Arc::new(AtomicUsize::new(0));
    let gateway = Gateway::new(
        toml::from_str(CONFIG).unwrap(),
        clients(&calls),
        [("shared".into(), 1)].into(),
    )
    .unwrap();
    let (mut a, mut b, mut c) = (
        gateway.route("solve"),
        gateway.route("review"),
        gateway.route("solve"),
    );
    let req = Request {
        goal: "测试",
        ..Default::default()
    };
    let (first, second, third) = tokio::join!(biased;a.respond(req),b.respond(req),c.respond(req));
    assert!(first.is_ok() && second.is_ok());
    assert_eq!(third, Err(ModelError::Busy));
    assert!(c.respond(req).await.is_ok());
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}
#[derive(Clone)]
struct Replies(std::collections::VecDeque<Result<Turn, ModelError>>);
impl Model for Replies {
    async fn respond(&mut self, request: Request<'_>) -> Result<Turn, ModelError> {
        if self.0.len() < 4 {
            assert_eq!(request.previous[0].result.call_id, "call-1");
        }
        self.0.pop_front().unwrap()
    }
}

#[tokio::test(start_paused = true)]
async fn retry_only_the_model_request_not_the_previous_tool() {
    use spore::{agent::StopReason, config::Fixture};
    let f = Fixture::read(&include_bytes!("fixtures/sum_once.json")[..]).unwrap();
    for (error, expected, count) in [
        (ModelError::RateLimited, State::Completed("42".into()), 4),
        (
            ModelError::Unauthorized,
            State::Stopped(StopReason::Model(ModelError::Unauthorized)),
            2,
        ),
    ] {
        let config: Models = toml::from_str(
            "mode='single'\ndefault='a'\nallowed=['a']\n[providers.a]\nquota_group='shared'",
        )
        .unwrap();
        let model = Replies(
            [
                Ok(f.model_turns[0].clone()),
                Err(error),
                Err(ModelError::Unavailable),
                Ok(f.model_turns[1].clone()),
            ]
            .into(),
        );
        let gateway = Gateway::new(
            config,
            [("a".into(), model)].into(),
            [("shared".into(), 1)].into(),
        )
        .unwrap();
        let mut agent = Agent::new(&f.task, 5, Instant::now() + Duration::from_secs(5));
        let mut tools = FixtureTools::default();
        agent
            .run(
                &mut gateway.route("review"),
                &mut tools,
                Instant::now,
                |s| s == "42",
            )
            .await;
        assert_eq!(agent.state(), &expected);
        assert_eq!(agent.model_calls(), count);
        assert_eq!(tools.executions(), 1);
    }
}
#[tokio::test(start_paused = true)]
async fn retry_before_reserved_answer_keeps_backoff_and_does_not_replay_tools() {
    use spore::config::Fixture;
    struct Limited {
        turns: Vec<Turn>,
        calls: usize,
    }
    impl Model for Limited {
        fn retry_after(&self) -> Option<Duration> {
            Some(Duration::from_secs(2))
        }
        async fn respond(&mut self, req: Request<'_>) -> Result<Turn, ModelError> {
            self.calls += 1;
            match self.calls {
                1 => Ok(self.turns[0].clone()),
                2 => {
                    assert!(!req.tools.is_empty());
                    Err(ModelError::RateLimited)
                }
                3 => {
                    assert!(req.tools.is_empty());
                    assert!(req.feedback.unwrap().contains("最后一次"));
                    assert_eq!(req.previous[0].result.call_id, "call-1");
                    Ok(self.turns[1].clone())
                }
                _ => unreachable!(),
            }
        }
    }
    let f = Fixture::read(&include_bytes!("fixtures/sum_once.json")[..]).unwrap();
    let mut agent = Agent::new(&f.task, 3, Instant::now() + Duration::from_secs(5));
    agent.track_progress(std::num::NonZeroUsize::new(2));
    let mut tools = FixtureTools::default();
    let mut model = Limited {
        turns: f.model_turns,
        calls: 0,
    };
    let start = tokio::time::Instant::now();
    agent
        .run(&mut model, &mut tools, Instant::now, |s| s == "42")
        .await;
    assert_eq!(agent.state(), &State::Completed("42".into()));
    assert_eq!(agent.model_calls(), 3);
    assert_eq!(tools.executions(), 1);
    assert!(start.elapsed() >= Duration::from_secs(2));
}

#[tokio::test(start_paused = true)]
async fn rate_limit_wait_is_cancellable_and_consumes_no_permit() {
    struct Limited;
    impl Model for Limited {
        fn retry_after(&self) -> Option<Duration> {
            Some(Duration::from_secs(10))
        }
        async fn respond(&mut self, _: Request<'_>) -> Result<Turn, ModelError> {
            Err(ModelError::RateLimited)
        }
    }
    let task = Task {
        id: "q".into(),
        goal: "等待".into(),
    };
    let mut agent = Agent::new(&task, 9, Instant::now() + Duration::from_secs(50));
    let rt = spore::kernel::runtime::Runtime::new(1, 1, 1, 1).unwrap();
    let mut tools = FixtureTools::default();
    let mut model = Limited;
    let check = async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let free = rt.available();
        assert_eq!((free.agents, free.execution, free.models), (0, 1, 1));
        assert!(rt.shutdown(Duration::from_secs(1)).await);
    };
    let (outcome, ()) = tokio::join!(rt.run(&mut agent, &mut model, &mut tools, |_| true), check);
    outcome.unwrap();
    assert_eq!(agent.model_calls(), 1);
    assert_eq!(
        agent.state(),
        &State::Stopped(spore::agent::StopReason::Cancelled)
    );
}

#[tokio::test(start_paused = true)]
async fn transient_unavailable_burst_recovers_across_exponential_backoff() {
    let config: Models = toml::from_str(
        "mode='single'\ndefault='a'\nallowed=['a']\n[providers.a]\nquota_group='shared'",
    )
    .unwrap();
    #[derive(Clone)]
    struct Burst(std::collections::VecDeque<Result<Turn, ModelError>>);
    impl Model for Burst {
        async fn respond(&mut self, _: Request<'_>) -> Result<Turn, ModelError> {
            self.0.pop_front().unwrap()
        }
    }
    let model = Burst(
        [
            Err(ModelError::Unavailable),
            Err(ModelError::Unavailable),
            Err(ModelError::Transport),
            Err(ModelError::Unavailable),
            Ok(Turn::Final { text: "ok".into() }),
        ]
        .into(),
    );
    let gateway = Gateway::new(
        config,
        [("a".into(), model)].into(),
        [("shared".into(), 1)].into(),
    )
    .unwrap();
    let task = Task {
        id: "burst".into(),
        goal: "恢复".into(),
    };
    let mut agent = Agent::new(&task, 10, Instant::now() + Duration::from_secs(30));
    let mut tools = FixtureTools::default();
    agent
        .run(&mut gateway.route("solve"), &mut tools, Instant::now, |s| {
            s == "ok"
        })
        .await;
    assert_eq!(agent.state(), &State::Completed("ok".into()));
    assert_eq!(agent.model_calls(), 5);
}
