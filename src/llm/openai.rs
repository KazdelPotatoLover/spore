//! 根据显式端点选择 Chat Completions 或 Responses。离线夹具不会创建客户端。
mod responses;
pub use responses::ResponseIssue;
use std::time::Duration;

use reqwest::{
    Client, Url,
    header::{AUTHORIZATION, HeaderValue},
    redirect,
};
use serde::{Deserialize, Serialize, Serializer, ser::SerializeSeq};
use serde_json::{Value, json};

use super::{Exchange, Model, ModelError, Request, Turn};
use crate::tool::{ToolCall, ToolResult, ToolSpec};

const RESPONSE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Usage {
    #[serde(alias = "input_tokens")]
    pub prompt_tokens: u64,
    #[serde(alias = "output_tokens")]
    pub completion_tokens: u64,
}

#[derive(Clone)]
pub struct OpenAi {
    client: Client,
    url: Url,
    authorization: Option<HeaderValue>,
    model: String,
    usage: Option<Usage>,
    response_issue: Option<ResponseIssue>,
    reported: usize,
    tokens: u64,
    retry_after: Option<Duration>,
    output_limit: Option<u64>,
    adaptive_cap: u64,
    timeout: Duration,
}

impl OpenAi {
    pub fn new(endpoint: &str, model: &str) -> Result<Self, ModelError> {
        let timeout = Duration::from_secs(30);
        let url = Url::parse(endpoint).map_err(|_| ModelError::InvalidRequest)?;
        let client = Client::builder()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .timeout(timeout)
            .build()?;
        Ok(Self {
            client,
            url,
            authorization: None,
            model: model.into(),
            usage: None,
            response_issue: None,
            reported: 0,
            tokens: 0,
            retry_after: None,
            output_limit: None,
            adaptive_cap: 24_576,
            timeout,
        })
    }

    /// 限制截断恢复时可增长的范围。工作台确认的每次输出上限不是起始建议值。
    #[cfg(feature = "console")]
    pub(crate) fn cap_adaptation(&mut self, tokens: u64) {
        self.adaptive_cap = self.adaptive_cap.min(tokens);
    }

    /// 配置单次 HTTP 模型请求超时（范围 1–300 秒），适配较慢的推理模型。
    pub fn with_timeout(mut self, timeout: Duration) -> Result<Self, ModelError> {
        if timeout.is_zero() || timeout > Duration::from_secs(300) {
            return Err(ModelError::InvalidRequest);
        }
        self.client = Client::builder()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .timeout(timeout)
            .build()?;
        self.timeout = timeout;
        Ok(self)
    }

    /// 凭证只用于当前端点。明文 HTTP 仅允许本地回环夹具。
    pub fn with_api_key(self, key: &str) -> Result<Self, ModelError> {
        self.with_api_key_inner(key, false)
    }

    /// 仅在受控内网或隔离沙箱网关明确要求明文 HTTP 时由调用方显式启用。
    pub fn with_api_key_over_trusted_http(self, key: &str) -> Result<Self, ModelError> {
        self.with_api_key_inner(key, true)
    }

    fn with_api_key_inner(
        mut self,
        key: &str,
        allow_trusted_http: bool,
    ) -> Result<Self, ModelError> {
        let local = self.url.scheme() == "http" && self.url.host_str() == Some("127.0.0.1");
        let scheme_ok = self.url.scheme() == "https"
            || local
            || (allow_trusted_http && self.url.scheme() == "http");
        if !scheme_ok
            || !self.url.username().is_empty()
            || self.url.password().is_some()
            || self.url.query().is_some()
            || self.url.fragment().is_some()
            || self.model.trim().is_empty()
            || key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(ModelError::InvalidRequest);
        }
        let mut header = HeaderValue::from_str(&format!("Bearer {key}"))
            .map_err(|_| ModelError::InvalidRequest)?;
        header.set_sensitive(true);
        self.authorization = Some(header);
        Ok(self)
    }

    /// 最近一次请求的服务端用量，缺失时不推算为零。
    pub fn usage(&self) -> Option<Usage> {
        self.usage
    }

    /// 最近一次 Responses 协议错误的脱敏分类。每次发起请求时重置。
    pub fn response_issue(&self) -> Option<ResponseIssue> {
        self.response_issue
    }

    /// 返回本客户端收到用量的请求数及其合计 Token，不估算缺失回执。
    pub fn confirmed_usage(&self) -> (usize, u64) {
        (self.reported, self.tokens)
    }
}

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u64>,
    #[serde(serialize_with = "messages")]
    messages: Request<'a>,
    #[serde(
        skip_serializing_if = "<[ToolSpec]>::is_empty",
        serialize_with = "definitions"
    )]
    tools: &'a [ToolSpec],
}

#[derive(Serialize)]
struct Definition<'a> {
    r#type: &'static str,
    function: &'a ToolSpec,
}

fn definitions<S: Serializer>(tools: &[ToolSpec], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(tools.iter().map(|function| Definition {
        r#type: "function",
        function,
    }))
}

#[derive(Serialize)]
#[serde(tag = "role", rename_all = "snake_case")]
enum Message<'a> {
    System {
        content: &'a str,
    },
    User {
        content: &'a str,
    },
    Assistant {
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<&'a str>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<Value>,
    },
    Tool {
        tool_call_id: &'a str,
        content: String,
    },
}

fn rounds<'a>(
    request: &Request<'a>,
) -> impl Iterator<Item = (Option<&'a str>, &'a [Exchange], Option<&'a str>)> {
    let earlier = request
        .history
        .iter()
        .map(|r| (r.assistant.as_deref(), r.exchanges.as_ref(), r.feedback));
    let latest = (request.assistant, request.previous, request.feedback);
    earlier.chain([latest])
}

fn result_content(result: &ToolResult) -> String {
    match &result.outcome {
        Ok(v) => v.to_string(),
        Err(error) => json!({"error":error}).to_string(),
    }
}

/// 逐条写入 reqwest 的发送缓冲；仅当前批次需要转换协议中的 JSON 字符串。
fn messages<S: Serializer>(request: &Request<'_>, serializer: S) -> Result<S::Ok, S::Error> {
    let mut seq = serializer.serialize_seq(None)?;
    if let Some(content) = request.system {
        seq.serialize_element(&Message::System { content })?;
    }
    for &(question, answer) in request.dialogue {
        seq.serialize_element(&Message::User { content: question })?;
        seq.serialize_element(&Message::Assistant {
            content: Some(answer),
            tool_calls: Vec::new(),
        })?;
    }
    seq.serialize_element(&Message::User {
        content: request.goal,
    })?;
    for (content, exchanges, feedback) in rounds(request) {
        if content.is_some() || !exchanges.is_empty() {
            let tool_calls = exchanges
                .iter()
                .map(|e| {
                    let c = &e.call;
                    json!({"id":c.id,"type":"function","function":{
                        "name":c.name,"arguments":c.arguments.to_string()
                    }})
                })
                .collect();
            seq.serialize_element(&Message::Assistant {
                content,
                tool_calls,
            })?;
        }
        for exchange in exchanges {
            let result = &exchange.result;
            seq.serialize_element(&Message::Tool {
                tool_call_id: &result.call_id,
                content: result_content(result),
            })?;
        }
        if let Some(content) = feedback {
            seq.serialize_element(&Message::User { content })?;
        }
    }
    seq.end()
}

#[derive(Deserialize)]
struct Reply {
    choices: [Choice; 1],
    usage: Option<Usage>,
}

#[test]
fn follow_up_preserves_roles_for_chat() {
    let request = Request {
        dialogue: &[("第一问", "回答")],
        goal: "追问",
        ..Default::default()
    };
    let body = Body {
        model: "local",
        stream: false,
        max_tokens: None,
        messages: request,
        tools: &[],
    };
    assert_eq!(
        serde_json::to_value(body).unwrap()["messages"],
        json!([
            {"role":"user","content":"第一问"}, {"role":"assistant","content":"回答"}, {"role":"user","content":"追问"}
        ])
    );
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
    fn request_timeout(&self) -> Duration {
        self.timeout
    }
    fn output_truncated(&self) -> bool {
        self.response_issue == Some(ResponseIssue::MaxOutputTokens)
    }
    fn bump_output_limit(&mut self) -> bool {
        let Some(current) = self.output_limit else {
            return false;
        };
        if current >= self.adaptive_cap {
            return false;
        }
        let bumped = current.saturating_mul(3).div_ceil(2).min(self.adaptive_cap);
        if bumped > current {
            self.output_limit = Some(bumped);
            true
        } else {
            false
        }
    }

    async fn respond(&mut self, request: Request<'_>) -> Result<Turn, ModelError> {
        self.usage = None;
        self.response_issue = None;
        self.retry_after = None;
        let mut outgoing = self.client.post(self.url.clone());
        if let Some(auth) = &self.authorization {
            outgoing = outgoing.header(AUTHORIZATION, auth.clone());
        }
        let responses = self
            .url
            .path()
            .trim_end_matches('/')
            .ends_with("/responses");
        let outgoing = if responses {
            responses::post(outgoing, self, request)
        } else {
            outgoing.json(&Body {
                model: &self.model,
                stream: false,
                max_tokens: self.output_limit,
                messages: request,
                tools: request.tools,
            })
        };
        let response = outgoing.send().await?;
        self.retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .map(Duration::from_secs);
        let mut response = response.error_for_status()?;
        if !response.status().is_success() {
            return Err(ModelError::Rejected);
        }
        let size = response.content_length().unwrap_or_default();
        if size > RESPONSE_BYTES as u64 {
            return Err(ModelError::TooLarge);
        }
        let mut bytes = Vec::with_capacity(size as usize);
        while let Some(chunk) = response.chunk().await? {
            if bytes.len() + chunk.len() > RESPONSE_BYTES {
                return Err(ModelError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        let turn = if responses {
            responses::parse(&bytes, &mut self.usage)
                .inspect_err(|issue| self.response_issue = Some(*issue))
                .ok()
        } else {
            let Reply {
                choices: [choice],
                usage,
            } = serde_json::from_slice(&bytes).map_err(|_| ModelError::Protocol)?;
            self.usage = usage;
            if choice.finish_reason == "length" {
                self.response_issue = Some(ResponseIssue::MaxOutputTokens);
            }
            choice.turn()
        };
        if let Some(tokens) = self.billed_tokens() {
            self.tokens = self
                .tokens
                .checked_add(tokens)
                .ok_or(ModelError::Protocol)?;
            self.reported += 1;
            #[cfg(feature = "console")]
            crate::kernel::monitor::usage(tokens);
        }
        turn.ok_or(ModelError::Protocol)
    }
}
