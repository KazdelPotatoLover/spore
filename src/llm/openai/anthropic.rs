//! Messages 的非流式请求与完整终态。工具结果是 user 内容块，不能当作普通指令。
use super::{OpenAi, Request, ResponseIssue, ToolCall, Turn, Usage, result_content, rounds};
use serde::Deserialize;
use serde_json::{Value, json};

pub const MESSAGES_VERSION: &str = "2023-06-01";

pub(super) fn post(
    builder: reqwest::RequestBuilder,
    model: &OpenAi,
    request: Request<'_>,
) -> reqwest::RequestBuilder {
    let mut messages = Vec::new();
    for &(question, answer) in request.dialogue {
        messages.push(json!({"role":"user","content":question}));
        messages.push(json!({"role":"assistant","content":answer}));
    }
    messages.push(json!({"role":"user","content":request.goal}));
    for (text, _, exchanges, feedback) in rounds(&request) {
        let mut assistant = Vec::new();
        let mut user = Vec::new();
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            assistant.push(json!({"type":"text","text":text}));
        }
        for exchange in exchanges {
            let call = &exchange.call;
            assistant.push(
                json!({"type":"tool_use","id":call.id,"name":call.name,"input":call.arguments}),
            );
            let result = &exchange.result;
            user.push(json!({"type":"tool_result","tool_use_id":result.call_id,
                "content":result_content(result),"is_error":result.outcome.is_err()}));
        }
        if let Some(text) = feedback {
            user.push(json!({"type":"text","text":text}));
        }
        if !assistant.is_empty() {
            messages.push(json!({"role":"assistant","content":assistant}));
        }
        if !user.is_empty() {
            messages.push(json!({"role":"user","content":user}));
        }
    }
    let mut body =
        json!({"model":model.model,"max_tokens":model.output_limit.unwrap_or(8192),"stream":false});
    body["messages"] = Value::Array(messages);
    if let Some(system) = request.system {
        body["system"] = json!(system);
    }
    if !request.tools.is_empty() {
        body["tools"] = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "name":tool.name,"description":tool.description,"input_schema":tool.parameters
                })
            })
            .collect();
    }
    builder
        .header("anthropic-version", MESSAGES_VERSION)
        .json(&body)
}

#[derive(Deserialize)]
struct Reply {
    role: String,
    stop_reason: String,
    content: Vec<Value>,
    usage: Option<Usage>,
}

pub(super) fn parse(bytes: &[u8], usage: &mut Option<Usage>) -> Result<Turn, ResponseIssue> {
    use ResponseIssue::*;
    let reply: Reply = serde_json::from_slice(bytes).map_err(|_| InvalidEnvelope)?;
    if reply.role != "assistant" {
        return Err(InvalidEnvelope);
    }
    *usage = reply.usage;
    let tool_use = match reply.stop_reason.as_str() {
        "max_tokens" => return Err(MaxOutputTokens),
        "refusal" => return Err(Refusal),
        "tool_use" => true,
        "end_turn" | "stop_sequence" => false,
        _ => return Err(Incomplete),
    };
    let mut text = String::new();
    let mut calls = Vec::new();
    for mut block in reply.content {
        match block["type"].as_str() {
            Some("text") => text.push_str(block["text"].as_str().ok_or(InvalidOutput)?),
            Some("thinking" | "redacted_thinking") => (),
            Some("tool_use") if tool_use && block["input"].is_object() => {
                let id = block["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(InvalidToolCall)?;
                let name = block["name"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(InvalidToolCall)?;
                calls.push(ToolCall {
                    id: id.into(),
                    name: name.into(),
                    arguments: block["input"].take(),
                });
            }
            _ => return Err(InvalidOutput),
        }
    }
    if tool_use && calls.is_empty() {
        return Err(InvalidToolCall);
    }
    if tool_use {
        Ok(Turn::ToolCalls {
            calls,
            text: (!text.trim().is_empty()).then_some(text),
        })
    } else if text.trim().is_empty() {
        Err(EmptyOutput)
    } else {
        Ok(Turn::Final { text })
    }
}
