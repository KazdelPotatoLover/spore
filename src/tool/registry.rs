use super::{ToolCall, ToolError, ToolResult, ToolSpec, Tools, native};
use std::path::{Path, PathBuf};
use tokio::sync::OwnedSemaphorePermit;

/// 一个任务的工具快照。注册时过滤，派发前再次核对当前权限。
pub struct Registry<'a> {
    root: PathBuf,
    allowed: &'a (dyn Fn(&str) -> bool + Sync),
    specs: Vec<ToolSpec>,
}

impl<'a> Registry<'a> {
    pub fn new(root: &Path, allowed: &'a (dyn Fn(&str) -> bool + Sync)) -> std::io::Result<Self> {
        let root = root.canonicalize()?;
        let specs = [native::read_spec()]
            .into_iter()
            .filter(|s| allowed(s.name))
            .collect();
        Ok(Self {
            root,
            allowed,
            specs,
        })
    }

    async fn dispatch(
        &self,
        call: &ToolCall,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<serde_json::Value, ToolError> {
        if !self.specs.iter().any(|s| s.name == call.name) {
            return Err(ToolError::UnknownTool);
        }
        if !(self.allowed)(&call.name) {
            return Err(ToolError::Denied);
        }
        let args = call
            .arguments
            .as_object()
            .filter(|o| o.len() == 1)
            .ok_or(ToolError::InvalidArguments)?;
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or(ToolError::InvalidArguments)?
            .to_owned();
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            native::read(&root, Path::new(&path))
        })
        .await
        .map_err(|_| ToolError::Io)?
    }
}

impl Tools for Registry<'_> {
    fn definitions(&self) -> &[ToolSpec] {
        &self.specs
    }
    fn independent(&self, call: &ToolCall) -> bool {
        call.name == "read_text"
    }
    async fn invoke(&self, call: &ToolCall) -> ToolResult {
        ToolResult {
            call_id: call.id.clone(),
            outcome: self.dispatch(call, None).await,
        }
    }
    async fn invoke_permitted(&self, call: &ToolCall, permit: OwnedSemaphorePermit) -> ToolResult {
        ToolResult {
            call_id: call.id.clone(),
            outcome: self.dispatch(call, Some(permit)).await,
        }
    }
}
