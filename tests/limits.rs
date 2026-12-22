use spore::agent::{Agent, State, StopReason, Task};
use spore::llm::{Model, ModelError, Request, Turn};
use spore::tool::FixtureTools;
use std::time::{Duration, Instant};

struct Slow;
impl Model for Slow {
    async fn respond(&mut self, _: Request<'_>) -> Result<Turn, ModelError> {
        std::future::pending().await
    }
}

fn task() -> Task {
    Task {
        id: "test".into(),
        goal: "直接回答".into(),
    }
}

#[tokio::test(start_paused = true)]
async fn timeout_and_cancellation_release_the_request() {
    let task = task();
    for (cancel_after, reason) in [
        (1, StopReason::Cancelled),
        (60, StopReason::Model(ModelError::Timeout)),
    ] {
        let mut agent = Agent::new(&task, 2, Instant::now() + Duration::from_secs(90));
        agent
            .run_until(
                &mut Slow,
                &mut FixtureTools::default(),
                Instant::now,
                |_| false,
                tokio::time::sleep(Duration::from_secs(cancel_after)),
            )
            .await;
        assert_eq!(agent.state(), &State::Stopped(reason));
        assert_eq!(agent.model_calls(), 1);
        assert_eq!(agent.in_flight(), 0);
    }
}
