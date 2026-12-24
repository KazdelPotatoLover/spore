use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use serde::Deserialize;
use serde_json::{Value, json};

pub mod composite;
#[cfg(unix)]
pub mod exec;
pub mod executor;
mod native;
pub mod registry;
#[cfg(unix)]
pub mod script;

pub use composite::Composite;

#[derive(Debug, Clone, PartialEq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

impl ToolCall {
    /// 监控和接力摘要都不能直接记录模型提供的任意名称。
    pub(crate) fn registered_name(&self, definitions: &[ToolSpec]) -> &'static str {
        definitions
            .iter()
            .find(|def| def.name == self.name)
            .map_or("未授权工具", |def| def.name)
    }

    /// 搜索正文同样可能泄露文件内容。委派和最终派发都必须核对读取权限。
    pub(crate) fn permitted(&self, allows: impl Fn(&str) -> bool) -> bool {
        allows(&self.name)
            && (self.name != "find"
                || self.arguments.get("content").is_none()
                || allows("read_text"))
    }
}

/// 装配、过滤和委派时只复制句柄，协议层仍序列化原始定义。
pub type ToolSpec = Arc<ToolDefinition>;

#[derive(Debug, PartialEq, serde::Serialize)]
pub struct ToolDefinition {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum ToolError {
    UnknownTool,
    InvalidArguments,
    Overflow,
    OutputLimit,
    Denied,
    Io,
    Dependency,
    Timeout,
    ProcessFailed,
    CleanupPending,
    Budget,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ToolResult {
    pub call_id: String,
    pub outcome: Result<Value, ToolError>,
}

/// 只暴露本任务获准的定义；实际调用仍需校验名称和参数。
pub trait Tools: Sync {
    fn definitions(&self) -> &[ToolSpec];
    fn begin_round(&mut self, _task: &str, _round: usize) {}
    fn finish(&mut self) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }
    /// 若外部权威工具（如判题提交）已确认任务完成，返回最终结果以立即结题，避免多余轮次。
    fn completed_answer(&self) -> Option<String> {
        None
    }
    /// 可选的轮次后轻量提醒（例如长时间占用稀缺资源槽位），由外层按需注入反馈。
    fn round_advisory(&mut self) -> Option<&'static str> {
        None
    }
    fn independent(&self, _call: &ToolCall) -> bool {
        false
    }
    fn invoke(&self, call: &ToolCall) -> impl Future<Output = ToolResult> + Send;
    /// 转交实际执行者持有，避免取消调用方时提前归还阻塞任务名额。
    fn invoke_permitted(
        &self,
        call: &ToolCall,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> impl Future<Output = ToolResult> + Send {
        async move {
            let _permit = permit;
            self.invoke(call).await
        }
    }
}

/// 离线测试专用，不注册脚本或其他后备执行方式。
#[derive(Default)]
pub struct FixtureTools {
    executions: AtomicUsize,
}

static FIXTURE: LazyLock<[ToolSpec; 1]> = LazyLock::new(|| {
    [Arc::new(ToolDefinition {
        name: "fixture_sum",
        description: "将两个有符号 64 位整数相加",
        parameters: json!({
            "type": "object",
            "properties": {"a": {"type": "integer"}, "b": {"type": "integer"}},
            "required": ["a", "b"],
            "additionalProperties": false
        }),
    })]
});

impl FixtureTools {
    /// 不计入执行前被拒绝的请求。
    pub fn executions(&self) -> usize {
        self.executions.load(Ordering::Relaxed)
    }

    fn sum(&self, args: &Value) -> Result<Value, ToolError> {
        let Some(object) = args.as_object().filter(|obj| obj.len() == 2) else {
            return Err(ToolError::InvalidArguments);
        };
        let integer = |key: &str| {
            object
                .get(key)
                .and_then(Value::as_i64)
                .ok_or(ToolError::InvalidArguments)
        };
        let (a, b) = (integer("a")?, integer("b")?);
        self.executions.fetch_add(1, Ordering::Relaxed);
        a.checked_add(b).map(Value::from).ok_or(ToolError::Overflow)
    }
}

impl Tools for FixtureTools {
    fn definitions(&self) -> &[ToolSpec] {
        &*FIXTURE
    }

    fn independent(&self, call: &ToolCall) -> bool {
        call.name == FIXTURE[0].name
    }

    async fn invoke(&self, call: &ToolCall) -> ToolResult {
        let outcome = if call.name == FIXTURE[0].name {
            self.sum(&call.arguments)
        } else {
            Err(ToolError::UnknownTool)
        };
        ToolResult {
            call_id: call.id.clone(),
            outcome,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(arguments: Value) -> ToolCall {
        ToolCall {
            id: "call-1".into(),
            name: "fixture_sum".into(),
            arguments,
        }
    }

    #[tokio::test]
    async fn sum_preserves_id_and_checks_overflow() {
        let tools = FixtureTools::default();
        let sum = tools.invoke(&call(json!({"a": -17, "b": 25}))).await;
        assert_eq!(sum.call_id, "call-1");
        assert_eq!(sum.outcome, Ok(json!(8)));
        for (a, b) in [(i64::MAX, 1), (i64::MIN, -1)] {
            let result = tools.invoke(&call(json!({"a": a, "b": b}))).await;
            assert_eq!(result.outcome, Err(ToolError::Overflow));
        }
        assert_eq!(tools.executions(), 3);
    }

    #[tokio::test]
    async fn invalid_arguments_and_unknown_names_never_execute() {
        let tools = FixtureTools::default();
        for args in [
            json!({"a": 1}),
            json!({"a": "1", "b": 2}),
            json!({"a": 1, "b": 2.5}),
            json!({"a": 1, "b": 2, "extra": 3}),
            json!([1, 2]),
        ] {
            let result = tools.invoke(&call(args)).await;
            assert_eq!(result.outcome, Err(ToolError::InvalidArguments));
            assert_eq!(result.call_id, "call-1");
        }
        let mut unknown = call(json!({"a": 1, "b": 2}));
        unknown.name = "not_registered".into();
        assert_eq!(
            tools.invoke(&unknown).await.outcome,
            Err(ToolError::UnknownTool)
        );
        assert_eq!(tools.executions(), 0);
    }
}
