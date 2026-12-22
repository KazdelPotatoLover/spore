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
        previous: &[],
        tools: &[],
        feedback: None,
    };
    let (first, second, third) = tokio::join!(biased;a.respond(req),b.respond(req),c.respond(req));
    assert!(first.is_ok() && second.is_ok());
    assert_eq!(third, Err(ModelError::Busy));
    assert!(c.respond(req).await.is_ok());
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}
