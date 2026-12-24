use super::{ToolCall, ToolError, ToolResult, ToolSpec, Tools, native};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::OwnedSemaphorePermit;

enum Allow<'a> {
    Borrowed(&'a (dyn Fn(&str) -> bool + Sync)),
    Owned(Arc<[String]>),
}

impl Allow<'_> {
    fn allows(&self, name: &str) -> bool {
        match self {
            Self::Borrowed(f) => f(name),
            Self::Owned(list) => list.iter().any(|item| item == name),
        }
    }
}

/// 每个任务只保留获准工具的共享句柄。目录、计数与权限仍然隔离。
pub struct Registry<'a> {
    project: bool,
    root: PathBuf,
    reads: AtomicUsize,
    read_page_limit: usize,
    allowed: Allow<'a>,
    specs: Vec<ToolSpec>,
    write_enabled: bool,
    #[cfg(unix)]
    exec: Option<super::exec::ExecRunner>,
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
            project: false,
            root,
            reads: AtomicUsize::new(0),
            read_page_limit: native::DEFAULT_PAGE_SIZE,
            allowed: Allow::Borrowed(allowed),
            specs,
            write_enabled: false,
            #[cfg(unix)]
            exec: None,
            #[cfg(unix)]
            scripts: Default::default(),
        })
    }

    /// 供异步任务或跨线程调度创建拥有独立白名单的 `'static` 注册表。
    pub fn with_allowed_list(
        root: &Path,
        allowed: impl IntoIterator<Item = String>,
    ) -> std::io::Result<Registry<'static>> {
        let root = root.canonicalize()?;
        let list: Arc<[String]> = allowed.into_iter().collect();
        let allow = Allow::Owned(list);
        let specs = native::CATALOG
            .iter()
            .filter(|s| allow.allows(s.name))
            .cloned()
            .collect();
        Ok(Registry {
            project: false,
            root,
            reads: AtomicUsize::new(0),
            read_page_limit: native::DEFAULT_PAGE_SIZE,
            allowed: allow,
            specs,
            write_enabled: false,
            #[cfg(unix)]
            exec: None,
            #[cfg(unix)]
            scripts: Default::default(),
        })
    }

    #[cfg(feature = "console")]
    pub(crate) fn project_privacy(mut self, enabled: bool) -> Self {
        self.project = enabled;
        self
    }

    /// 调整 `read_text` 单页字节上限（默认 1024，最高 16384），减少读取源码或日志的轮次开销。
    pub fn set_read_page_limit(&mut self, max_bytes: usize) {
        let limit = max_bytes.clamp(1, native::MAX_PAGE_SIZE);
        self.read_page_limit = limit;
        if let Some(slot) = self.specs.iter_mut().find(|s| s.name == "read_text") {
            *slot = native::read_spec(limit);
        }
    }

    /// 成功的原生文件读取次数，不含被拒绝的调用。
    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::Relaxed)
    }

    /// 显式开启工作区受限文本写入工具（默认关闭，不改变只读注册表语义）；若白名单包含 `edit_text` 一并开放。
    pub fn enable_write(&mut self) -> Result<(), ToolError> {
        if !self.allowed.allows("write_text") {
            return Err(ToolError::Denied);
        }
        if !self.write_enabled {
            self.specs.push(native::write::SPEC.clone());
            if self.allowed.allows("edit_text") {
                self.specs.push(native::write::EDIT_SPEC.clone());
            }
            self.write_enabled = true;
        }
        Ok(())
    }

    /// 显式开启受控命令执行工具，仅应在隔离容器/沙箱环境中由宿主启用。
    #[cfg(unix)]
    pub fn enable_exec(&mut self, policy: super::exec::ExecPolicy) -> Result<(), ToolError> {
        if !self.allowed.allows("exec") {
            return Err(ToolError::Denied);
        }
        let runner = super::exec::ExecRunner::new(policy)?;
        if self.exec.is_none() {
            self.specs.push(super::exec::SPEC.clone());
        }
        self.exec = Some(runner);
        Ok(())
    }

    /// 仅供宿主注册审核过的只读脚本，模型只能提供一个普通字符串参数。
    #[cfg(unix)]
    pub fn register(
        &mut self,
        name: &'static str,
        script: super::script::Script,
    ) -> Result<(), ToolError> {
        if !self.allowed.allows(name) {
            return Err(ToolError::Denied);
        }
        if name.is_empty()
            || native::CATALOG.iter().any(|s| s.name == name)
            || matches!(name, "write_text" | "edit_text" | "exec")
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
        if !call.permitted(|name| {
            self.specs.iter().any(|s| s.name == name) && self.allowed.allows(name)
        }) {
            return Err(ToolError::Denied);
        }
        if !call.arguments.is_object() {
            return Err(ToolError::InvalidArguments);
        }
        #[cfg(unix)]
        if call.name == "exec" {
            let runner = self.exec.as_ref().ok_or(ToolError::UnknownTool)?;
            let args = super::exec::ExecArgs::deserialize(&call.arguments)
                .map_err(|_| ToolError::InvalidArguments)?;
            return runner.run(&self.root, args, permit).await;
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
            Write(native::write::WriteText),
            Edit(native::write::EditText),
        }
        let operation = match call.name.as_str() {
            "read_text" => native::ReadText::deserialize(&call.arguments).map(Operation::Read),
            "find" => native::Find::deserialize(&call.arguments).map(Operation::Find),
            "write_text" if self.write_enabled => {
                native::write::WriteText::deserialize(&call.arguments).map(Operation::Write)
            }
            "edit_text" if self.write_enabled && self.allowed.allows("edit_text") => {
                native::write::EditText::deserialize(&call.arguments).map(Operation::Edit)
            }
            _ => return Err(ToolError::UnknownTool),
        }
        .map_err(|_| ToolError::InvalidArguments)?;
        let root = self.root.clone();
        let project = cfg!(feature = "console") && self.project;
        let read_page_limit = self.read_page_limit;
        let value = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            match operation {
                Operation::Read(args) => native::read(&root, args, project, read_page_limit),
                Operation::Find(args) => args.run(&root, project),
                Operation::Write(args) => native::write::write(&root, args),
                Operation::Edit(args) => native::write::edit(&root, args),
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
