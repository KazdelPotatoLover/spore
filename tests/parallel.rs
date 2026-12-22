use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::json;
use spore::agent::{Agent, State, Task};
use spore::llm::{Model, ModelError, Request, Turn};
use spore::tool::{ToolCall, ToolError, ToolResult, ToolSpec, Tools};

struct Batch;

impl Model for Batch {
    async fn respond(&mut self, request: Request<'_>) -> Result<Turn, ModelError> {
        if request.previous.is_empty() {
            let calls = ["slow", "bad", "write1", "write2"].map(|id| ToolCall {
                id: id.into(),
                name: if id.starts_with("write") {
                    "write"
                } else {
                    "read"
                }
                .into(),
                arguments: json!({}),
            });
            return Ok(Turn::ToolCalls {
                text: None,
                calls: calls.into(),
            });
        }
        let results: Vec<_> = request
            .previous
            .iter()
            .map(|e| e.result.call_id.as_str())
            .collect();
        assert_eq!(results, ["slow", "bad", "write1", "write2"]);
        assert_eq!(
            request.previous[1].result.outcome,
            Err(ToolError::InvalidArguments)
        );
        Ok(Turn::Final { text: "ok".into() })
    }
}

#[derive(Default)]
struct Trace(Mutex<Vec<String>>);

impl Tools for Trace {
    fn definitions(&self) -> &[ToolSpec] {
        &[]
    }
    fn independent(&self, call: &ToolCall) -> bool {
        call.name == "read"
    }
    async fn invoke(&self, call: &ToolCall) -> ToolResult {
        self.0.lock().unwrap().push(format!("{}+", call.id));
        if call.id != "bad" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        self.0.lock().unwrap().push(format!("{}-", call.id));
        let outcome = if call.id == "bad" {
            Err(ToolError::InvalidArguments)
        } else {
            Ok(json!(1))
        };
        ToolResult {
            call_id: call.id.clone(),
            outcome,
        }
    }
}

#[tokio::test(start_paused = true)]
async fn reads_finish_out_of_order_and_writes_never_overlap() {
    let task = Task {
        id: "order".into(),
        goal: "按序回填".into(),
    };
    let mut agent = Agent::new(&task, 2, Instant::now() + Duration::from_secs(1));
    let mut trace = Trace::default();
    agent
        .run(&mut Batch, &mut trace, Instant::now, |text| text == "ok")
        .await;
    assert_eq!(agent.state(), &State::Completed("ok".into()));
    assert_eq!(agent.model_calls(), 2);
    assert_eq!(
        trace.0.into_inner().unwrap(),
        [
            "slow+", "bad+", "bad-", "slow-", "write1+", "write1-", "write2+", "write2-"
        ]
    );
}
