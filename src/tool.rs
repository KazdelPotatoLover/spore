use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolError {
    UnknownTool,
    InvalidArguments,
    Overflow,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    pub call_id: String,
    pub outcome: Result<Value, ToolError>,
}

/// 只暴露本任务获准的定义；实际调用仍需校验名称和参数。
pub trait Tools {
    fn definitions(&self) -> &[ToolSpec];
    fn invoke(&mut self, call: &ToolCall) -> ToolResult;
}

/// 离线测试专用，不注册脚本或其他后备执行方式。
pub struct FixtureTools {
    specs: [ToolSpec; 1],
    executions: usize,
}

impl Default for FixtureTools {
    fn default() -> Self {
        Self {
            specs: [ToolSpec {
                name: "fixture_sum",
                description: "将两个有符号 64 位整数相加",
                parameters: json!({
                    "type": "object",
                    "properties": {"a": {"type": "integer"}, "b": {"type": "integer"}},
                    "required": ["a", "b"],
                    "additionalProperties": false
                }),
            }],
            executions: 0,
        }
    }
}

impl FixtureTools {
    /// 不计入执行前被拒绝的请求。
    pub fn executions(&self) -> usize {
        self.executions
    }

    fn sum(&mut self, args: &Value) -> Result<Value, ToolError> {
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
        self.executions += 1;
        a.checked_add(b).map(Value::from).ok_or(ToolError::Overflow)
    }
}

impl Tools for FixtureTools {
    fn definitions(&self) -> &[ToolSpec] {
        &self.specs
    }

    fn invoke(&mut self, call: &ToolCall) -> ToolResult {
        let outcome = if call.name == self.specs[0].name {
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

    #[test]
    fn sum_preserves_id_and_checks_overflow() {
        let mut tools = FixtureTools::default();
        let sum = tools.invoke(&call(json!({"a": -17, "b": 25})));
        assert_eq!(sum.call_id, "call-1");
        assert_eq!(sum.outcome, Ok(json!(8)));
        for (a, b) in [(i64::MAX, 1), (i64::MIN, -1)] {
            let result = tools.invoke(&call(json!({"a": a, "b": b})));
            assert_eq!(result.outcome, Err(ToolError::Overflow));
        }
        assert_eq!(tools.executions(), 3);
    }

    #[test]
    fn invalid_arguments_and_unknown_names_never_execute() {
        let mut tools = FixtureTools::default();
        for args in [
            json!({"a": 1}),
            json!({"a": "1", "b": 2}),
            json!({"a": 1, "b": 2.5}),
            json!({"a": 1, "b": 2, "extra": 3}),
            json!([1, 2]),
        ] {
            let result = tools.invoke(&call(args));
            assert_eq!(result.outcome, Err(ToolError::InvalidArguments));
            assert_eq!(result.call_id, "call-1");
        }
        let mut unknown = call(json!({"a": 1, "b": 2}));
        unknown.name = "not_registered".into();
        assert_eq!(tools.invoke(&unknown).outcome, Err(ToolError::UnknownTool));
        assert_eq!(tools.executions(), 0);
    }
}
