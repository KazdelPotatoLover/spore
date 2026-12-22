//! Responses 使用扁平工具定义和 call_id；仅消费完整终态，不执行流中的片段。
use super::{OpenAi, Request, ToolSpec, Turn, Usage, result_content, rounds};
use crate::tool::ToolCall;
use serde::{Deserialize, Serialize, Serializer, ser::SerializeSeq};
use serde_json::{Value, json};

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    stream: bool,
    store: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u64>,
    #[serde(serialize_with = "input")]
    input: Request<'a>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<Definition<'a>>,
}

#[derive(Serialize)]
struct Definition<'a> {
    r#type: &'static str,
    #[serde(flatten)]
    spec: &'a ToolSpec,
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
        max_output_tokens: model.output_limit,
        input: request,
        tools: request
            .tools
            .iter()
            .map(|spec| Definition {
                r#type: "function",
                spec,
            })
            .collect(),
    })
}

fn input<S: Serializer>(request: &Request<'_>, serializer: S) -> Result<S::Ok, S::Error> {
    let mut seq = serializer.serialize_seq(None)?;
    seq.serialize_element(
        &json!({"role":"user","content":[{"type":"input_text","text":request.goal}]}),
    )?;
    for (text, exchanges, feedback) in rounds(request) {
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

#[derive(Deserialize)]
struct Response {
    status: String,
    output: Vec<Value>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Event {
    #[serde(rename = "response.completed")]
    Completed { response: Response },
    #[serde(
        rename = "error",
        alias = "response.failed",
        alias = "response.incomplete"
    )]
    Failed,
    #[serde(other)]
    Partial,
}

fn complete(bytes: &[u8]) -> Option<Response> {
    let text = std::str::from_utf8(bytes).ok()?.trim();
    if text.starts_with('{') {
        return serde_json::from_str(text).ok();
    }
    for data in text.lines().filter_map(|line| line.strip_prefix("data:")) {
        match serde_json::from_str(data).ok()? {
            Event::Completed { response } => return Some(response),
            Event::Failed => return None,
            Event::Partial => {}
        }
    }
    None
}

pub(super) fn parse(bytes: &[u8]) -> Option<(Turn, Option<Usage>)> {
    let response = complete(bytes)?;
    if response.status != "completed" {
        return None;
    }
    let mut text = String::new();
    let mut calls = Vec::new();
    for item in response.output {
        if item.get("status").is_some_and(|s| s != "completed") {
            return None;
        }
        match item["type"].as_str()? {
            "reasoning" => {}
            "message" if item["role"] == "assistant" => {
                for part in item["content"].as_array()? {
                    if part["type"] != "output_text" {
                        return None;
                    }
                    text.push_str(part["text"].as_str()?);
                }
            }
            "function_call" => {
                let arguments: Value = serde_json::from_str(item["arguments"].as_str()?).ok()?;
                if !arguments.is_object() {
                    return None;
                }
                calls.push(ToolCall {
                    id: item["call_id"].as_str()?.into(),
                    name: item["name"].as_str()?.into(),
                    arguments,
                });
            }
            _ => return None,
        }
    }
    let turn = if calls.is_empty() {
        if text.trim().is_empty() {
            return None;
        }
        Turn::Final { text }
    } else {
        Turn::ToolCalls {
            calls,
            text: (!text.is_empty()).then_some(text),
        }
    };
    Some((turn, response.usage))
}
