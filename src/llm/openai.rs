//! 根据显式端点选择 Chat Completions、Responses 或 Messages。不自动回退协议。
mod anthropic;
mod responses;
pub use anthropic::MESSAGES_VERSION;
pub use responses::ResponseIssue;
use std::collections::BTreeMap;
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
    streaming: bool,
    reasoning_passthrough: bool,
    last_reasoning: Option<String>,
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
            adaptive_cap: 16_384,
            timeout,
            streaming: false,
            reasoning_passthrough: false,
            last_reasoning: None,
        })
    }

    /// 限制截断恢复时可增长的范围。工作台确认的每次输出上限不是起始建议值。
    #[cfg(feature = "console")]
    pub(crate) fn cap_adaptation(&mut self, tokens: u64) {
        self.adaptive_cap = self.adaptive_cap.min(tokens);
    }

    /// 配置单次 HTTP 模型请求超时（范围 1–600 秒），适配较慢的推理模型。
    pub fn with_timeout(mut self, timeout: Duration) -> Result<Self, ModelError> {
        if timeout.is_zero() || timeout > Duration::from_secs(600) {
            return Err(ModelError::InvalidRequest);
        }
        self.timeout = timeout;
        self.client = build_client(self.timeout, self.streaming)?;
        Ok(self)
    }

    /// 为 Chat Completions 显式启用 SSE 流式接收（默认关闭以保持既有非流式协议兼容）。
    /// 启用后按块空闲超时保活，避免高思考量模型在持续输出过程中被整包总超时误杀。
    pub fn with_streaming(mut self, enabled: bool) -> Result<Self, ModelError> {
        self.streaming = enabled;
        self.client = build_client(self.timeout, self.streaming)?;
        Ok(self)
    }

    /// 显式启用推理模型的 `reasoning_content` 工具调用轮次透传（默认关闭，只保留公开消息历史）。
    pub fn with_reasoning_passthrough(mut self, enabled: bool) -> Self {
        self.reasoning_passthrough = enabled;
        self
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
        let mut header = if self.is_messages() {
            HeaderValue::from_str(key)
        } else {
            HeaderValue::from_str(&format!("Bearer {key}"))
        }
        .map_err(|_| ModelError::InvalidRequest)?;
        header.set_sensitive(true);
        self.authorization = Some(header);
        Ok(self)
    }

    /// 最近一次请求的服务端用量，缺失时不推算为零。
    pub fn usage(&self) -> Option<Usage> {
        self.usage
    }

    fn is_messages(&self) -> bool {
        self.url.path().trim_end_matches('/').ends_with("/messages")
    }

    /// 最近一次协议错误的脱敏分类。每次发起请求时重置。
    pub fn response_issue(&self) -> Option<ResponseIssue> {
        self.response_issue
    }

    /// 返回本客户端收到用量的请求数及其合计 Token，不估算缺失回执。
    pub fn confirmed_usage(&self) -> (usize, u64) {
        (self.reported, self.tokens)
    }
}

fn build_client(timeout: Duration, streaming: bool) -> Result<Client, ModelError> {
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(redirect::Policy::none());
    if streaming {
        // 流式模式下使用连接/首包/读块保活，总耗时由外层按更宽窗口兜底。
        builder = builder.connect_timeout(Duration::from_secs(30));
    } else {
        builder = builder.timeout(timeout);
    }
    Ok(builder.build()?)
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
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
        #[serde(skip_serializing_if = "Option::is_none")]
        reasoning_content: Option<&'a str>,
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
) -> impl Iterator<
    Item = (
        Option<&'a str>,
        Option<&'a str>,
        &'a [Exchange],
        Option<&'a str>,
    ),
> {
    let earlier = request.history.iter().map(|r| {
        (
            r.assistant.as_deref(),
            r.reasoning.as_deref(),
            r.exchanges.as_ref(),
            r.feedback,
        )
    });
    let latest = (
        request.assistant,
        request.reasoning,
        request.previous,
        request.feedback,
    );
    earlier.chain([latest])
}

fn result_content(result: &ToolResult) -> String {
    match &result.outcome {
        Ok(v) => v.to_string(),
        Err(error) => json!({"error":error}).to_string(),
    }
}

/// 逐条写入 reqwest 的发送缓冲；仅当前批次需要转换协议中的 JSON 字符串。
/// 推理链 `reasoning_content` 仅在最后一个用户反馈之后的活跃工具调用链内回传，避免跨用户轮冗余。
fn messages<S: Serializer>(request: &Request<'_>, serializer: S) -> Result<S::Ok, S::Error> {
    let mut seq = serializer.serialize_seq(None)?;
    if let Some(content) = request.system {
        seq.serialize_element(&Message::System { content })?;
    }
    for &(question, answer) in request.dialogue {
        seq.serialize_element(&Message::User { content: question })?;
        seq.serialize_element(&Message::Assistant {
            content: Some(answer),
            reasoning_content: None,
            tool_calls: Vec::new(),
        })?;
    }
    seq.serialize_element(&Message::User {
        content: request.goal,
    })?;
    let all_rounds: Vec<_> = rounds(request).collect();
    let reasoning_start = all_rounds
        .iter()
        .rposition(|(_, _, _, fb)| fb.is_some())
        .map_or(0, |idx| idx + 1);
    for (idx, (content, reasoning, exchanges, feedback)) in all_rounds.into_iter().enumerate() {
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
            let reasoning_content = (idx >= reasoning_start && !exchanges.is_empty())
                .then_some(reasoning)
                .flatten();
            seq.serialize_element(&Message::Assistant {
                content,
                reasoning_content,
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
        stream_options: None,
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
    #[serde(default, alias = "reasoning")]
    reasoning_content: Option<String>,
    tool_calls: Option<Vec<Value>>,
}

impl Choice {
    fn turn(self) -> (Option<Turn>, Option<String>) {
        let msg = self.message;
        if msg.role != "assistant" {
            return (None, None);
        }
        let reasoning = msg.reasoning_content.filter(|s| !s.trim().is_empty());
        match self.finish_reason.as_str() {
            "tool_calls" => {
                let Some(raw_calls) = msg.tool_calls else {
                    return (None, None);
                };
                Self::parse_tool_calls(raw_calls, msg.content, reasoning)
            }
            "stop" => {
                if let Some(raw_calls) = msg.tool_calls.filter(|c| !c.is_empty()) {
                    return Self::parse_tool_calls(raw_calls, msg.content, reasoning);
                }
                let Some(text) = msg.content else {
                    return (None, None);
                };
                let turn = (!text.trim().is_empty()).then_some(Turn::Final { text });
                (turn, None)
            }
            _ => (None, None),
        }
    }

    fn parse_tool_calls(
        raw_calls: Vec<Value>,
        content: Option<String>,
        reasoning: Option<String>,
    ) -> (Option<Turn>, Option<String>) {
        let mut calls = Vec::new();
        for call in raw_calls {
            if call["type"] != "function" {
                return (None, None);
            }
            let fun = &call["function"];
            let Some(arg_str) = fun["arguments"].as_str() else {
                return (None, None);
            };
            let Ok(arguments) = serde_json::from_str::<Value>(arg_str) else {
                return (None, None);
            };
            if !arguments.is_object() {
                return (None, None);
            }
            let (Some(id), Some(name)) = (call["id"].as_str(), fun["name"].as_str()) else {
                return (None, None);
            };
            calls.push(ToolCall {
                id: id.to_owned(),
                name: name.to_owned(),
                arguments,
            });
        }
        (
            Some(Turn::ToolCalls {
                calls,
                text: content,
            }),
            reasoning,
        )
    }
}

#[derive(Default)]
struct StreamCallAcc {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
struct ChatStreamAcc {
    content: String,
    reasoning: String,
    calls: BTreeMap<usize, StreamCallAcc>,
    finish_reason: Option<String>,
    usage: Option<Usage>,
}

impl ChatStreamAcc {
    fn logical_bytes(&self) -> usize {
        let calls_bytes: usize = self
            .calls
            .values()
            .map(|c| c.id.len() + c.name.len() + c.arguments.len())
            .sum();
        self.content.len() + self.reasoning.len() + calls_bytes
    }

    fn feed_data(&mut self, data: &str) -> Result<(), ModelError> {
        let trimmed = data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return Ok(());
        }
        let chunk: Value = serde_json::from_str(trimmed).map_err(|_| ModelError::Protocol)?;
        if let Some(usage_val) = chunk.get("usage").filter(|v| !v.is_null())
            && let Ok(parsed) = serde_json::from_value::<Usage>(usage_val.clone())
        {
            self.usage = Some(parsed);
        }
        if let Some(choices) = chunk.get("choices").and_then(Value::as_array)
            && let Some(choice) = choices.first()
        {
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str)
                && !reason.is_empty()
            {
                self.finish_reason = Some(reason.to_owned());
            }
            if let Some(delta) = choice.get("delta") {
                if let Some(c) = delta.get("content").and_then(Value::as_str) {
                    self.content.push_str(c);
                }
                if let Some(r) = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(Value::as_str)
                {
                    self.reasoning.push_str(r);
                }
                if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                    for tc in tcs {
                        let idx = tc
                            .get("index")
                            .and_then(Value::as_u64)
                            .unwrap_or(self.calls.len() as u64)
                            as usize;
                        let entry = self.calls.entry(idx).or_default();
                        if let Some(id) = tc.get("id").and_then(Value::as_str)
                            && !id.is_empty()
                        {
                            entry.id.push_str(id);
                        }
                        if let Some(fun) = tc.get("function") {
                            if let Some(name) = fun.get("name").and_then(Value::as_str) {
                                entry.name.push_str(name);
                            }
                            if let Some(args) = fun.get("arguments").and_then(Value::as_str) {
                                entry.arguments.push_str(args);
                            }
                        }
                    }
                }
            }
        }
        if self.logical_bytes() > RESPONSE_BYTES {
            return Err(ModelError::TooLarge);
        }
        Ok(())
    }

    fn finish(
        self,
    ) -> (
        Option<Turn>,
        Option<String>,
        Option<Usage>,
        Option<ResponseIssue>,
    ) {
        let issue = (self.finish_reason.as_deref() == Some("length"))
            .then_some(ResponseIssue::MaxOutputTokens);
        let usage = self.usage;
        let reasoning = (!self.reasoning.trim().is_empty()).then_some(self.reasoning);
        let text = (!self.content.is_empty()).then_some(self.content);
        match self.finish_reason.as_deref() {
            Some("tool_calls") | Some("stop") if !self.calls.is_empty() => {
                let mut calls = Vec::with_capacity(self.calls.len());
                for acc in self.calls.into_values() {
                    let Ok(arguments) = serde_json::from_str::<Value>(&acc.arguments) else {
                        return (None, None, usage, issue);
                    };
                    if acc.id.is_empty() || acc.name.is_empty() || !arguments.is_object() {
                        return (None, None, usage, issue);
                    }
                    calls.push(ToolCall {
                        id: acc.id,
                        name: acc.name,
                        arguments,
                    });
                }
                (
                    Some(Turn::ToolCalls { calls, text }),
                    reasoning,
                    usage,
                    issue,
                )
            }
            Some("stop") if self.calls.is_empty() => {
                let turn = text
                    .filter(|t| !t.trim().is_empty())
                    .map(|t| Turn::Final { text: t });
                (turn, None, usage, issue)
            }
            _ => (None, None, usage, issue),
        }
    }
}

async fn read_chat_sse(
    response: &mut reqwest::Response,
    idle_timeout: Duration,
) -> Result<
    (
        Option<Turn>,
        Option<String>,
        Option<Usage>,
        Option<ResponseIssue>,
    ),
    ModelError,
> {
    let mut acc = ChatStreamAcc::default();
    let mut pending = Vec::new();
    let mut saw_event = false;
    let mut done = false;
    while !done
        && let Some(chunk) = tokio::time::timeout(idle_timeout, response.chunk())
            .await
            .map_err(|_| ModelError::Timeout)??
    {
        pending.extend_from_slice(&chunk);
        if pending.len() > RESPONSE_BYTES {
            return Err(ModelError::TooLarge);
        }
        while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = pending.drain(..=pos).collect();
            let line = std::str::from_utf8(&line_bytes)
                .map_err(|_| ModelError::Protocol)?
                .trim_end_matches(['\r', '\n']);
            if let Some(data) = line.strip_prefix("data:") {
                saw_event = true;
                if data.trim() == "[DONE]" {
                    done = true;
                    break;
                }
                acc.feed_data(data)?;
            }
        }
    }
    if !pending.is_empty() {
        let line = std::str::from_utf8(&pending)
            .map_err(|_| ModelError::Protocol)?
            .trim_end_matches(['\r', '\n']);
        if let Some(data) = line.strip_prefix("data:") {
            saw_event = true;
            acc.feed_data(data)?;
        }
    }
    if !saw_event {
        return Err(ModelError::Protocol);
    }
    Ok(acc.finish())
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
        if self.streaming {
            // 流式模式由单块空闲超时保活，外层总预算放宽至 2x（上限 600s）避免长思考半路误杀。
            self.timeout.saturating_mul(2).min(Duration::from_secs(600))
        } else {
            self.timeout
        }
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
    fn take_reasoning(&mut self) -> Option<String> {
        self.reasoning_passthrough
            .then(|| self.last_reasoning.take())
            .flatten()
    }

    async fn respond(&mut self, request: Request<'_>) -> Result<Turn, ModelError> {
        self.usage = None;
        self.response_issue = None;
        self.retry_after = None;
        self.last_reasoning = None;
        let mut outgoing = self.client.post(self.url.clone());
        let messages = self.is_messages();
        if let Some(auth) = &self.authorization {
            let name = if messages {
                "x-api-key"
            } else {
                AUTHORIZATION.as_str()
            };
            outgoing = outgoing.header(name, auth.clone());
        }
        let responses = self
            .url
            .path()
            .trim_end_matches('/')
            .ends_with("/responses");
        let outgoing = if responses {
            responses::post(outgoing, self, request)
        } else if messages {
            anthropic::post(outgoing, self, request)
        } else {
            outgoing.json(&Body {
                model: &self.model,
                stream: self.streaming,
                stream_options: self.streaming.then_some(StreamOptions {
                    include_usage: true,
                }),
                max_tokens: self.output_limit,
                messages: request,
                tools: request.tools,
            })
        };
        let idle_timeout = self.timeout;
        let response = tokio::time::timeout(idle_timeout, outgoing.send())
            .await
            .map_err(|_| ModelError::Timeout)??;
        self.retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .map(Duration::from_secs);
        let mut response = response.error_for_status()?;
        if !response.status().is_success() {
            return Err(ModelError::Rejected);
        }
        let is_sse_content = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));
        let turn = if !responses && !messages && self.streaming && is_sse_content {
            let (turn, reasoning, usage, issue) =
                read_chat_sse(&mut response, idle_timeout).await?;
            self.usage = usage;
            self.response_issue = issue;
            self.last_reasoning = self.reasoning_passthrough.then_some(reasoning).flatten();
            turn
        } else {
            let size = response.content_length().unwrap_or_default();
            if size > RESPONSE_BYTES as u64 {
                return Err(ModelError::TooLarge);
            }
            let mut bytes = Vec::with_capacity(size as usize);
            while let Some(chunk) = tokio::time::timeout(idle_timeout, response.chunk())
                .await
                .map_err(|_| ModelError::Timeout)??
            {
                if bytes.len() + chunk.len() > RESPONSE_BYTES {
                    return Err(ModelError::TooLarge);
                }
                bytes.extend_from_slice(&chunk);
            }
            if responses || messages {
                let parse = if messages {
                    anthropic::parse
                } else {
                    responses::parse
                };
                parse(&bytes, &mut self.usage)
                    .inspect_err(|issue| self.response_issue = Some(*issue))
                    .ok()
            } else {
                let trimmed_start = bytes
                    .iter()
                    .position(|b| !b.is_ascii_whitespace())
                    .unwrap_or(0);
                let is_json_body = bytes.get(trimmed_start) == Some(&b'{');
                if self.streaming && !is_json_body {
                    let mut acc = ChatStreamAcc::default();
                    let text = std::str::from_utf8(&bytes).map_err(|_| ModelError::Protocol)?;
                    let mut saw_event = false;
                    for raw_line in text.lines() {
                        let line = raw_line.trim_end_matches('\r');
                        if let Some(data) = line.strip_prefix("data:") {
                            saw_event = true;
                            acc.feed_data(data)?;
                        }
                    }
                    if !saw_event {
                        return Err(ModelError::Protocol);
                    }
                    let (turn, reasoning, usage, issue) = acc.finish();
                    self.usage = usage;
                    self.response_issue = issue;
                    self.last_reasoning = self.reasoning_passthrough.then_some(reasoning).flatten();
                    turn
                } else {
                    let Reply {
                        choices: [choice],
                        usage,
                    } = serde_json::from_slice(&bytes).map_err(|_| ModelError::Protocol)?;
                    self.usage = usage;
                    if choice.finish_reason == "length" {
                        self.response_issue = Some(ResponseIssue::MaxOutputTokens);
                    }
                    let (turn, reasoning) = choice.turn();
                    self.last_reasoning = self.reasoning_passthrough.then_some(reasoning).flatten();
                    turn
                }
            }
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
