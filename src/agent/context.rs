use std::io::{self, Write};

use crate::tool::{ToolError, ToolResult};

pub(super) const INPUT_BYTES: usize = 64 * 1024;
pub(super) const OUTPUT_BYTES: usize = 8192;

/// 按内部 JSON 字节计量，不为计算长度再复制整份消息。
struct Remaining(usize);

impl Write for Remaining {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or(io::ErrorKind::FileTooLarge)?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn fits(value: &impl serde::Serialize, limit: usize) -> bool {
    serde_json::to_writer(Remaining(limit), value).is_ok()
}

pub(super) fn limit_result(result: &mut ToolResult) {
    if result
        .outcome
        .as_ref()
        .is_ok_and(|value| !fits(value, OUTPUT_BYTES))
    {
        result.outcome = Err(ToolError::OutputLimit);
    }
}
#[test]
fn result_limit_keeps_the_id_and_counts_encoded_bytes() {
    let mut result = ToolResult {
        call_id: "c".into(),
        outcome: Ok(serde_json::Value::String("界".repeat(3000))),
    };
    limit_result(&mut result);
    assert_eq!(result.call_id, "c");
    assert_eq!(result.outcome, Err(ToolError::OutputLimit));
}
