//! 组合多个独立 `Tools` 实现，按工具名静态分派并拒绝重名。
use super::{ToolCall, ToolError, ToolResult, ToolSpec, Tools};
use tokio::sync::OwnedSemaphorePermit;

pub struct Composite<A, B> {
    first: A,
    second: B,
    specs: Vec<ToolSpec>,
}

impl<A: Tools, B: Tools> Composite<A, B> {
    pub fn new(first: A, second: B) -> Result<Self, ToolError> {
        let mut specs = Vec::with_capacity(first.definitions().len() + second.definitions().len());
        specs.extend_from_slice(first.definitions());
        for spec in second.definitions() {
            if specs.iter().any(|existing| existing.name == spec.name) {
                return Err(ToolError::Denied);
            }
            specs.push(spec.clone());
        }
        Ok(Self {
            first,
            second,
            specs,
        })
    }

    pub fn first(&self) -> &A {
        &self.first
    }

    pub fn second(&self) -> &B {
        &self.second
    }

    pub fn into_inner(self) -> (A, B) {
        (self.first, self.second)
    }

    fn in_first(&self, name: &str) -> bool {
        self.first.definitions().iter().any(|s| s.name == name)
    }

    fn in_second(&self, name: &str) -> bool {
        self.second.definitions().iter().any(|s| s.name == name)
    }
}

impl<A: Tools + Send, B: Tools + Send> Tools for Composite<A, B> {
    fn definitions(&self) -> &[ToolSpec] {
        &self.specs
    }

    fn begin_round(&mut self, task: &str, round: usize) {
        self.first.begin_round(task, round);
        self.second.begin_round(task, round);
    }

    async fn finish(&mut self) {
        self.first.finish().await;
        self.second.finish().await;
    }

    fn completed_answer(&self) -> Option<String> {
        self.first
            .completed_answer()
            .or_else(|| self.second.completed_answer())
    }

    fn round_advisory(&mut self) -> Option<&'static str> {
        self.first
            .round_advisory()
            .or_else(|| self.second.round_advisory())
    }

    fn independent(&self, call: &ToolCall) -> bool {
        if self.in_first(&call.name) {
            self.first.independent(call)
        } else if self.in_second(&call.name) {
            self.second.independent(call)
        } else {
            false
        }
    }

    async fn invoke(&self, call: &ToolCall) -> ToolResult {
        if self.in_first(&call.name) {
            self.first.invoke(call).await
        } else if self.in_second(&call.name) {
            self.second.invoke(call).await
        } else {
            ToolResult {
                call_id: call.id.clone(),
                outcome: Err(ToolError::UnknownTool),
            }
        }
    }

    async fn invoke_permitted(&self, call: &ToolCall, permit: OwnedSemaphorePermit) -> ToolResult {
        if self.in_first(&call.name) {
            self.first.invoke_permitted(call, permit).await
        } else if self.in_second(&call.name) {
            self.second.invoke_permitted(call, permit).await
        } else {
            drop(permit);
            ToolResult {
                call_id: call.id.clone(),
                outcome: Err(ToolError::UnknownTool),
            }
        }
    }
}
