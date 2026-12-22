use super::{ToolCall, ToolError, ToolResult, ToolSpec, Tools, native};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::OwnedSemaphorePermit;

/// 一个任务的工具快照。注册时过滤，派发前再次核对当前权限。
pub struct Registry<'a> {
    root: PathBuf,
    reads: AtomicUsize,
    allowed: &'a (dyn Fn(&str) -> bool + Sync),
    specs: Vec<ToolSpec>,
    #[cfg(unix)]
    scripts: std::collections::BTreeMap<&'static str, super::script::Script>,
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
            reads: AtomicUsize::new(0),
            allowed,
            specs,
            #[cfg(unix)]
            scripts: Default::default(),
        })
    }

    /// 成功的原生文件读取次数，不含被拒绝的调用。
    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::Relaxed)
    }

    /// 仅供宿主注册审核过的只读脚本，模型只能提供一个普通字符串参数。
    #[cfg(unix)]
    pub fn register(
        &mut self,
        name: &'static str,
        script: super::script::Script,
    ) -> Result<(), ToolError> {
        if !(self.allowed)(name) {
            return Err(ToolError::Denied);
        }
        if name.is_empty()
            || self.specs.iter().any(|s| s.name == name)
            || !script.interpreter.is_absolute()
            || !script.path.is_absolute()
            || script.timeout.is_zero()
        {
            return Err(ToolError::InvalidArguments);
        }
        self.scripts.insert(name, script);
        self.specs.push(ToolSpec {name,description:"运行已注册的可信脚本",parameters:serde_json::json!({
            "type":"object","properties":{"input":{"type":"string"}},"required":["input"],"additionalProperties":false
        })});
        Ok(())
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
        #[cfg(unix)]
        if let Some(script) = self.scripts.get(call.name.as_str()) {
            let input = args
                .get("input")
                .and_then(|v| v.as_str())
                .ok_or(ToolError::InvalidArguments)?;
            return script.run(&self.root, input, permit).await;
        }
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or(ToolError::InvalidArguments)?
            .to_owned();
        let root = self.root.clone();
        let value = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            native::read(&root, Path::new(&path))
        })
        .await
        .map_err(|_| ToolError::Io)??;
        self.reads.fetch_add(1, Ordering::Relaxed);
        Ok(value)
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
