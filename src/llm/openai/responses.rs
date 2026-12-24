//! Responses 使用扁平工具定义和 call_id；仅消费完整终态，不执行流中的片段。
use super::{OpenAi, Request, ToolSpec, Turn, Usage, result_content, rounds};
use crate::tool::ToolCall;
use serde::{Deserialize, Serialize, Serializer, ser::SerializeSeq};
use serde_json::{Value, json};
use std::borrow::Cow;

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    stream: bool,
    store: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u64>,
    #[serde(serialize_with = "input")]
    input: Request<'a>,
    #[serde(
        skip_serializing_if = "<[ToolSpec]>::is_empty",
        serialize_with = "definitions"
    )]
    tools: &'a [ToolSpec],
}

#[derive(Serialize)]
struct Definition<'a> {
    r#type: &'static str,
    // 保留分页、搜索等可选参数，不将其自动改为必填。
    strict: bool,
    #[serde(flatten)]
    spec: &'a ToolSpec,
}

fn definitions<S: Serializer>(tools: &[ToolSpec], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(tools.iter().map(|spec| Definition {
        r#type: "function",
        strict: false,
        spec,
    }))
}

pub(super) fn post(
    builder: reqwest::RequestBuilder,
    model: &OpenAi,
    request: Request<'_>,
) -> reqwest::RequestBuilder {
    builder.json(&Body {
        model: &model.model,
        stream: true,
        store: false,
        instructions: request.system,
        max_output_tokens: model.output_limit,
        input: request,
        tools: request.tools,
    })
}

fn input<S: Serializer>(request: &Request<'_>, serializer: S) -> Result<S::Ok, S::Error> {
    let mut seq = serializer.serialize_seq(None)?;
    for &(question, answer) in request.dialogue {
        seq.serialize_element(
            &json!({"role":"user","content":[{"type":"input_text","text":question}]}),
        )?;
        seq.serialize_element(&json!({"role":"assistant","content":answer}))?;
    }
    seq.serialize_element(
        &json!({"role":"user","content":[{"type":"input_text","text":request.goal}]}),
    )?;
    for (text, _reasoning, exchanges, feedback) in rounds(request) {
        if let Some(content) = text {
            seq.serialize_element(&json!({"role":"assistant","content":content}))?;
        }
        for pair in exchanges {
            let c = &pair.call;
            seq.serialize_element(&json!({"type":"function_call","call_id":c.id,"name":c.name,"arguments":c.arguments.to_string()}))?;
        }
        for pair in exchanges {
            seq.serialize_element(&json!({"type":"function_call_output","call_id":pair.result.call_id,"output":result_content(&pair.result)}))?;
        }
        if let Some(content) = feedback {
            seq.serialize_element(&json!({"role":"user","content":content}))?;
        }
    }
    seq.end()
}

#[test]
fn follow_up_preserves_roles_for_responses() {
    let request = Request {
        dialogue: &[("第一问", "回答")],
        goal: "追问",
        ..Default::default()
    };
    let body = Body {
        model: "local",
        stream: true,
        store: false,
        instructions: request.system,
        max_output_tokens: None,
        input: request,
        tools: &[],
    };
    let value = serde_json::to_value(body).unwrap();
    assert_eq!(value["input"][0]["content"][0]["text"], "第一问");
    assert_eq!(
        value["input"][1],
        json!({"role":"assistant","content":"回答"})
    );
    assert_eq!(value["input"][2]["content"][0]["text"], "追问");
}

/// 只对外提供固定分类，不在错误里保存模型输出、原始事件或服务端错误信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseIssue {
    InvalidEnvelope,
    MissingTerminal,
    Failed,
    Incomplete,
    MaxOutputTokens,
    ContentFilter,
    IncompleteItem,
    Refusal,
    InvalidOutput,
    InvalidToolCall,
    EmptyOutput,
}

#[derive(Deserialize)]
struct Response {
    status: Option<String>,
    output: Option<Vec<Value>>,
    usage: Option<Usage>,
    incomplete_details: Option<Value>,
}

impl Response {
    fn incomplete(&self) -> ResponseIssue {
        match self
            .incomplete_details
            .as_ref()
            .and_then(|d| d["reason"].as_str())
        {
            Some("max_output_tokens") => ResponseIssue::MaxOutputTokens,
            Some("content_filter") => ResponseIssue::ContentFilter,
            _ => ResponseIssue::Incomplete,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Event {
    #[serde(rename = "response.completed")]
    Completed { response: Response },
    #[serde(rename = "response.incomplete")]
    Incomplete { response: Response },
    #[serde(rename = "error", alias = "response.failed")]
    Failed { response: Option<Response> },
    #[serde(other)]
    Partial,
}

fn terminal(bytes: &[u8]) -> Result<Event, ResponseIssue> {
    use ResponseIssue::{InvalidEnvelope, MissingTerminal};
    let text = std::str::from_utf8(bytes)
        .map_err(|_| InvalidEnvelope)?
        .trim_start_matches('\u{feff}')
        .trim();
    if text.starts_with('{') {
        let response = serde_json::from_str(text).map_err(|_| InvalidEnvelope)?;
        return Ok(Event::Completed { response });
    }
    // SSE 以空行分隔事件。单行数据借用原缓冲，仅多行事件需要拼接。
    let mut data = Cow::Borrowed("");
    for line in text.lines().chain([""]) {
        if let Some(part) = line.strip_prefix("data:") {
            if data.is_empty() {
                data = Cow::Borrowed(part);
            } else {
                data.to_mut().push('\n');
                data.to_mut().push_str(part);
            }
        } else if line.is_empty() {
            match data.trim() {
                "" => {}
                "[DONE]" => break,
                payload => {
                    let event = serde_json::from_str(payload).map_err(|_| InvalidEnvelope)?;
                    if !matches!(event, Event::Partial) {
                        return Ok(event);
                    }
                }
            }
            data = Cow::Borrowed("");
        }
    }
    Err(MissingTerminal)
}

pub(super) fn parse(bytes: &[u8], usage: &mut Option<Usage>) -> Result<Turn, ResponseIssue> {
    use ResponseIssue::*;
    // 先取出终态回执，再验证输出。失败、截断或拒答也可能计费，但不能执行其中的调用。
    let response = match terminal(bytes)? {
        Event::Completed { response } => response,
        Event::Incomplete { response } => {
            *usage = response.usage;
            return Err(response.incomplete());
        }
        Event::Failed { response } => {
            *usage = response.and_then(|r| r.usage);
            return Err(Failed);
        }
        Event::Partial => return Err(MissingTerminal),
    };
    *usage = response.usage;
    match response.status.as_deref() {
        Some("completed") => {}
        Some("incomplete") => return Err(response.incomplete()),
        Some("failed") => return Err(Failed),
        _ => return Err(InvalidEnvelope),
    }
    let mut text = String::new();
    let mut calls = Vec::new();
    for item in response.output.ok_or(InvalidOutput)? {
        if item.get("status").is_some_and(|s| s != "completed") {
            return Err(IncompleteItem);
        }
        match item["type"].as_str().ok_or(InvalidOutput)? {
            "reasoning" => {}
            "message" if item["role"] == "assistant" => {
                for part in item["content"].as_array().ok_or(InvalidOutput)? {
                    match part["type"].as_str() {
                        Some("output_text") => {
                            text.push_str(part["text"].as_str().ok_or(InvalidOutput)?)
                        }
                        Some("refusal") => return Err(Refusal),
                        _ => return Err(InvalidOutput),
                    }
                }
            }
            "function_call" => {
                let arguments: Value =
                    serde_json::from_str(item["arguments"].as_str().ok_or(InvalidToolCall)?)
                        .map_err(|_| InvalidToolCall)?;
                if !arguments.is_object() {
                    return Err(InvalidToolCall);
                }
                calls.push(ToolCall {
                    id: item["call_id"].as_str().ok_or(InvalidToolCall)?.into(),
                    name: item["name"].as_str().ok_or(InvalidToolCall)?.into(),
                    arguments,
                });
            }
            _ => return Err(InvalidOutput),
        }
    }
    let turn = if calls.is_empty() {
        if text.trim().is_empty() {
            return Err(EmptyOutput);
        }
        Turn::Final { text }
    } else {
        Turn::ToolCalls {
            calls,
            text: (!text.is_empty()).then_some(text),
        }
    };
    Ok(turn)
}
