use std::io::{self, Write};

use crate::llm::{Exchange, Request, Round};
use crate::tool::{ToolError, ToolResult};
use serde_json::Value;

pub(super) const INPUT_BYTES: usize = 64 * 1024;
pub(super) const MAX_INPUT_BYTES: usize = 512 * 1024;
pub(super) const OUTPUT_BYTES: usize = 8192;
pub(super) const MAX_OUTPUT_BYTES: usize = 64 * 1024;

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

pub(super) fn encoded_len(value: &impl serde::Serialize) -> Option<usize> {
    let mut counter = Remaining(usize::MAX);
    serde_json::to_writer(&mut counter, value).ok()?;
    Some(usize::MAX - counter.0)
}

pub(super) fn limit_result_with(result: &mut ToolResult, limit: usize) {
    if result
        .outcome
        .as_ref()
        .is_ok_and(|value| !fits(value, limit))
    {
        result.outcome = Err(ToolError::OutputLimit);
    }
}

#[cfg(test)]
pub(super) fn limit_result(result: &mut ToolResult) {
    limit_result_with(result, OUTPUT_BYTES);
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
/// 只缩短大结果，完整保留调用、错误和公开文字。返回实际节省的编码字节。
fn compact(
    pairs: &mut [Exchange],
    need: usize,
    summarize: fn(&Value) -> Option<String>,
) -> Option<usize> {
    let mut saved = 0;
    for pair in pairs {
        if saved >= need {
            break;
        }
        let Ok(value) = &mut pair.result.outcome else {
            continue;
        };
        let bytes = encoded_len(value)?;
        if bytes <= 512 {
            continue;
        }
        let preview = summarize(value)
            .filter(|s| !s.is_empty() && s.len() <= 256 && fits(s, 400))
            .unwrap_or_else(|| {
                let raw = value.to_string();
                raw[..raw.floor_char_boundary(128)].to_owned()
            });
        *value = serde_json::json!({"preview":preview,"bytes":bytes,"truncated":true});
        saved += bytes - encoded_len(value)?;
    }
    Some(saved)
}

/// 最新轮原件用于判重；只有它单独也放不下才制作临时视图。旧轮可就地缩减。
pub(super) fn prepare<'a>(
    mut request: Request<'a>,
    history: &'a mut Vec<Round>,
    view: &'a mut Vec<Exchange>,
    limit: usize,
    summarize: fn(&Value) -> Option<String>,
) -> Option<(Request<'a>, usize)> {
    let mut bytes = encoded_len(&request)?;
    if bytes > limit && request.reasoning.is_some() {
        request.reasoning = None;
        bytes = encoded_len(&request)?;
    }
    if bytes > limit {
        *view = request.previous.to_vec();
        bytes -= compact(view, bytes - limit, summarize)?;
        if bytes > limit {
            return None;
        }
        request.previous = view;
    }
    // 空历史的两个方括号已计入 request，后续只调整发生变化的部分。
    bytes += encoded_len(history)? - 2;
    // 优先裁剪旧轮中的 reasoning_content，最大化保留完整工具调用与观测记录。
    for round in history.iter_mut() {
        if bytes <= limit {
            break;
        }
        if round.reasoning.is_some() {
            let before = encoded_len(round)?;
            round.reasoning = None;
            let after = encoded_len(round)?;
            bytes -= before.saturating_sub(after);
        }
    }
    for round in history.iter_mut() {
        if bytes <= limit {
            break;
        }
        bytes -= compact(&mut round.exchanges, bytes - limit, summarize)?;
    }
    while bytes > limit {
        // 优先保留首轮线索和近期纠错，整轮移除，连同一个分隔逗号。
        let index = history
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, round)| round.feedback.is_none())
            .map_or(0, |(i, _)| i);
        let removed = history.remove(index);
        bytes -= encoded_len(&removed)? + usize::from(!history.is_empty());
    }
    request.history = history;
    Some((request, bytes))
}
