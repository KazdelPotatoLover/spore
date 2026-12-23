use super::{ToolCall, ToolError, ToolResult, ToolSpec, Tools, native};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::OwnedSemaphorePermit;

/// 每个任务只保留获准工具的共享句柄。目录、计数与权限仍然隔离。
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
        let specs = native::CATALOG
            .iter()
            .filter(|s| allowed(s.name))
            .cloned()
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
            || native::CATALOG.iter().any(|s| s.name == name)
            || self.specs.iter().any(|s| s.name == name)
            || !script.interpreter.is_absolute()
            || !script.path.is_absolute()
            || script.timeout.is_zero()
        {
            return Err(ToolError::InvalidArguments);
        }
        self.scripts.insert(name, script);
        self.specs.push(ToolSpec::new(super::ToolDefinition {
            name,
            description: "运行已注册的可信脚本",
            parameters: serde_json::json!({
                "type":"object", "properties":{"input":{"type":"string"}},
                "required":["input"], "additionalProperties":false
            }),
        }));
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
        if !call.permitted(|name| self.specs.iter().any(|s| s.name == name) && (self.allowed)(name))
        {
            return Err(ToolError::Denied);
        }
        if !call.arguments.is_object() {
            return Err(ToolError::InvalidArguments);
        }
        #[cfg(unix)]
        if let Some(script) = self.scripts.get(call.name.as_str()) {
            let input = call
                .arguments
                .as_object()
                .filter(|o| o.len() == 1)
                .and_then(|o| o.get("input"))
                .and_then(|v| v.as_str())
                .ok_or(ToolError::InvalidArguments)?;
            return script.run(&self.root, input, permit).await;
        }
        enum Operation {
            Read(native::ReadText),
            Find(native::Find),
        }
        let operation = match call.name.as_str() {
            "read_text" => native::ReadText::deserialize(&call.arguments).map(Operation::Read),
            "find" => native::Find::deserialize(&call.arguments).map(Operation::Find),
            _ => return Err(ToolError::UnknownTool),
        }
        .map_err(|_| ToolError::InvalidArguments)?;
        let root = self.root.clone();
        let value = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            match operation {
                Operation::Read(args) => native::read(&root, args),
                Operation::Find(args) => args.run(&root),
            }
        })
        .await
        .map_err(|_| ToolError::Io)??;
        if call.name == "read_text" {
            self.reads.fetch_add(1, Ordering::Relaxed);
        }
        Ok(value)
    }
}

impl Tools for Registry<'_> {
    fn definitions(&self) -> &[ToolSpec] {
        &self.specs
    }
    fn independent(&self, call: &ToolCall) -> bool {
        matches!(call.name.as_str(), "read_text" | "find")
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
