//! 非流式聊天协议。端点由调用方显式提供，离线夹具不会创建客户端。
use std::time::Duration;

use reqwest::{Client, Url, redirect};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Exchange, Model, ModelError, Request, Turn};
use crate::tool::ToolCall;

const RESPONSE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

#[derive(Clone)]
pub struct OpenAi {
    client: Client,
    url: Url,
    model: String,
    usage: Option<Usage>,
    retry_after: Option<Duration>,
    output_limit: Option<u64>,
}

impl OpenAi {
    pub fn new(endpoint: &str, model: &str) -> Result<Self, ModelError> {
        let url = Url::parse(endpoint).map_err(|_| ModelError::InvalidRequest)?;
        let client = Client::builder()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            client,
            url,
            model: model.into(),
            usage: None,
            retry_after: None,
            output_limit: None,
        })
    }

    /// 最近一次请求的服务端用量，缺失时不推算为零。
    pub fn usage(&self) -> Option<Usage> {
        self.usage
    }
}

fn append_round(
    messages: &mut Vec<Value>,
    text: Option<&str>,
    exchanges: &[Exchange],
    feedback: Option<&str>,
) {
    if !exchanges.is_empty() {
        let calls: Vec<_> = exchanges.iter().map(|e| {
            let call = &e.call;
            json!({
            "id":call.id, "type":"function", "function":{"name":call.name,"arguments":call.arguments.to_string()}
            })
        }).collect();
        let mut message = json!({"role":"assistant", "tool_calls":calls});
        if let Some(text) = text {
            message["content"] = text.into();
        }
        messages.push(message);
    } else if let Some(text) = text {
        messages.push(json!({"role":"assistant","content":text}));
    }
    for exchange in exchanges {
        let result = &exchange.result;
        let content = match &result.outcome {
            Ok(value) => value.to_string(),
            Err(error) => json!({"error":format!("{error:?}")}).to_string(),
        };
        messages.push(json!({"role":"tool","tool_call_id":result.call_id,"content":content}));
    }
    if let Some(feedback) = feedback {
        messages.push(json!({"role":"user", "content":feedback}));
    }
}

fn body(model: &str, request: Request<'_>) -> Value {
    let mut messages = vec![json!({"role":"user", "content":request.goal})];
    for round in request.history {
        append_round(
            &mut messages,
            round.assistant.as_deref(),
            &round.exchanges,
            round.feedback,
        );
    }
    append_round(
        &mut messages,
        request.assistant,
        request.previous,
        request.feedback,
    );
    let mut data = json!({"model":model, "messages":messages, "stream":false});
    if !request.tools.is_empty() {
        data["tools"] = request
            .tools
            .iter()
            .map(|spec| json!({"type":"function","function":spec}))
            .collect();
    }
    data
}

#[derive(Deserialize)]
struct Reply {
    choices: [Choice; 1],
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Choice {
    finish_reason: String,
    message: Assistant,
}

#[derive(Deserialize)]
struct Assistant {
    role: String,
    content: Option<String>,
    tool_calls: Option<Vec<Value>>,
}

impl Choice {
    fn turn(self) -> Option<Turn> {
        let msg = self.message;
        if msg.role != "assistant" {
            return None;
        }
        match self.finish_reason.as_str() {
            "tool_calls" => {
                let mut calls = Vec::new();
                for call in msg.tool_calls? {
                    if call["type"] != "function" {
                        return None;
                    }
                    let fun = &call["function"];
                    let arguments: Value = serde_json::from_str(fun["arguments"].as_str()?).ok()?;
                    if !arguments.is_object() {
                        return None;
                    }
                    let call = ToolCall {
                        id: call["id"].as_str()?.to_owned(),
                        name: fun["name"].as_str()?.to_owned(),
                        arguments,
                    };
                    calls.push(call);
                }
                Some(Turn::ToolCalls {
                    calls,
                    text: msg.content,
                })
            }
            "stop" if msg.tool_calls.is_none() => {
                let text = msg.content?;
                (!text.trim().is_empty()).then_some(Turn::Final { text })
            }
            _ => None,
        }
    }
}

impl Model for OpenAi {
    fn billed_tokens(&self) -> Option<u64> {
        let usage = self.usage?;
        usage.prompt_tokens.checked_add(usage.completion_tokens)
    }
    fn set_output_limit(&mut self, tokens: u64) {
        self.output_limit = Some(tokens);
    }
    fn retry_after(&self) -> Option<Duration> {
        self.retry_after
    }

    async fn respond(&mut self, request: Request<'_>) -> Result<Turn, ModelError> {
        self.usage = None;
        self.retry_after = None;
        let mut data = body(&self.model, request);
        if let Some(tokens) = self.output_limit {
            data["max_tokens"] = tokens.into();
        }
        let response = self
            .client
            .post(self.url.clone())
            .json(&data)
            .send()
            .await?;
        self.retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .map(Duration::from_secs);
        let mut response = response.error_for_status()?;
        if !response.status().is_success() {
            return Err(ModelError::Rejected);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if bytes.len() + chunk.len() > RESPONSE_BYTES {
                return Err(ModelError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        let Reply {
            choices: [choice],
            usage,
        } = serde_json::from_slice(&bytes).map_err(|_| ModelError::Protocol)?;
        self.usage = usage;
        choice.turn().ok_or(ModelError::Protocol)
    }
}
