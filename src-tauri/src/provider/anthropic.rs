//! Anthropic 原生协议适配器（Claude）。
//!
//! 和 OpenAI 的差异：
//! - 端点 `/v1/messages`，认证头 `x-api-key` + `anthropic-version`
//! - system 是顶层字段，不放进 messages
//! - 流式事件带 `event:` 名称：message_start / content_block_delta / message_delta / message_stop
//! - 余额不足用 400 + "credit balance is too low"，由 net::classify_http 统一识别

use std::time::Instant;

use async_stream::try_stream;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, ErrorReason};
use crate::net;
use crate::provider::sse::{SseEvent, SseParser};
use crate::provider::types::*;

const ANTHROPIC_VERSION: &str = "2023-06-01";

pub struct AnthropicProvider {
    spec: &'static ProviderSpec,
    base_url: String,
}

impl AnthropicProvider {
    pub fn new(spec: &'static ProviderSpec, base_url: String) -> Self {
        Self { spec, base_url }
    }

    fn messages_url(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        if base.ends_with("/v1") {
            format!("{base}/messages")
        } else {
            format!("{base}/v1/messages")
        }
    }

    fn with_auth(&self, ctx: &ChatContext, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        builder
            .header("x-api-key", ctx.api_key.as_str())
            .header("anthropic-version", ANTHROPIC_VERSION)
    }

    fn build_body(&self, req: &ChatRequest) -> Value {
        let messages: Vec<Value> = req
            .messages
            .iter()
            .filter(|message| message.role != Role::System)
            .map(|message| json!({ "role": message.role.as_str(), "content": message.content }))
            .collect();

        let mut body = json!({
            "model": req.model,
            "max_tokens": req.max_tokens.unwrap_or(4096),
            "stream": true,
            "messages": messages,
        });
        if let Some(system) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
            body["system"] = json!(system);
        }
        if let Some(temperature) = req.temperature {
            body["temperature"] = json!(temperature);
        }
        body
    }

    async fn send_stream_request(
        &self,
        ctx: &ChatContext,
        url: &str,
        body: &Value,
    ) -> Result<reqwest::Response, AppError> {
        let builder = self
            .with_auth(ctx, ctx.client.post(url))
            .header("accept", "text/event-stream")
            .json(body);

        let outcome = tokio::time::timeout(net::REQUEST_TIMEOUT, builder.send()).await;
        let response = match outcome {
            Err(_) => {
                return Err(AppError::timeout("等待 Anthropic 响应超时（30 秒）")
                    .with_detail(format!("POST {url}")))
            }
            Ok(Err(error)) => return Err(net::classify_reqwest(&error)),
            Ok(Ok(response)) => response,
        };

        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let retry_after = net::parse_retry_after(response.headers());
        let text = response.text().await.unwrap_or_default();
        Err(net::classify_http(status.as_u16(), &text, retry_after))
    }
}

/// Anthropic 错误对象 → 统一错误。
pub(crate) fn map_anthropic_error(value: &Value) -> AppError {
    let error = value.get("error").unwrap_or(value);
    let kind = error
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("unknown_error");
    let text = error.to_string();

    let mapped = match kind {
        "authentication_error" | "permission_error" => {
            AppError::auth("Claude API key 无效或无权限").with_hint("请到设置页重新填写 Anthropic key")
        }
        "rate_limit_error" => AppError::new(ErrorReason::RateLimited, "Claude 请求被限流").retryable(),
        "overloaded_error" => {
            AppError::new(ErrorReason::ServerError, "Claude 服务过载").retryable()
        }
        "not_found_error" => {
            AppError::new(ErrorReason::ModelNotFound, "Claude 模型不存在或无权访问")
        }
        "invalid_request_error" => net::classify_http(400, &text, None),
        _ => net::classify_http(500, &text, None),
    };

    mapped.with_detail(net::extract_message(&text))
}

struct StreamState {
    sequence: u64,
    model: String,
    finish_reason: Option<FinishReason>,
    prompt_tokens: u32,
    completion_tokens: u32,
    usage_seen: bool,
    saw_done: bool,
}

fn translate(event: &SseEvent, state: &mut StreamState) -> Result<Vec<ChatEvent>, AppError> {
    let data = event.data.trim();
    if data.is_empty() {
        return Ok(vec![]);
    }
    let value: Value = match serde_json::from_str(data) {
        Ok(value) => value,
        Err(error) => {
            log::debug!("忽略非 JSON 的 Anthropic 事件（{}）", error);
            return Ok(vec![]);
        }
    };

    // event: 字段优先，其次看 JSON 里的 type。
    let kind = event
        .event
        .clone()
        .or_else(|| value.get("type").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default();

    let mut events = Vec::new();
    match kind.as_str() {
        "message_start" => {
            if let Some(input) = value
                .pointer("/message/usage/input_tokens")
                .and_then(Value::as_u64)
            {
                state.prompt_tokens = input as u32;
                state.usage_seen = true;
            }
        }
        "content_block_delta" => {
            if let Some(text) = value.pointer("/delta/text").and_then(Value::as_str) {
                if !text.is_empty() {
                    state.sequence += 1;
                    events.push(ChatEvent::Delta(DeltaChunk {
                        sequence: state.sequence,
                        model: state.model.clone(),
                        content: text.to_string(),
                    }));
                }
            }
        }
        "message_delta" => {
            if let Some(output) = value.pointer("/usage/output_tokens").and_then(Value::as_u64) {
                state.completion_tokens = output as u32;
                state.usage_seen = true;
            }
            if let Some(reason) = value.pointer("/delta/stop_reason").and_then(Value::as_str) {
                state.finish_reason = Some(FinishReason::from_anthropic(reason));
            }
        }
        "message_stop" => {
            state.saw_done = true;
        }
        "error" => {
            return Err(map_anthropic_error(&value));
        }
        // ping / content_block_start / content_block_stop / 未来新增事件：忽略
        _ => {}
    }

    Ok(events)
}

fn stream_response(
    response: reqwest::Response,
    model: String,
    cancel: Option<CancellationToken>,
) -> ChatStream {
    Box::pin(try_stream! {
        let started = Instant::now();
        let mut first_delta_at: Option<u128> = None;
        let mut bytes = response.bytes_stream();
        let mut parser = SseParser::new();
        let mut state = StreamState {
            sequence: 0,
            model,
            finish_reason: None,
            prompt_tokens: 0,
            completion_tokens: 0,
            usage_seen: false,
            saw_done: false,
        };

        'outer: loop {
            let next = {
                let token = cancel.clone();
                let cancelled = async move {
                    match token {
                        Some(token) => token.cancelled().await,
                        None => std::future::pending::<()>().await,
                    }
                };
                tokio::select! {
                    _ = cancelled => {
                        yield ChatEvent::Done(DoneChunk {
                            finish_reason: FinishReason::Interrupted,
                            usage: usage_of(&state),
                        });
                        return;
                    }
                    next = tokio::time::timeout(net::STREAM_IDLE_TIMEOUT, bytes.next()) => next,
                }
            };

            match next {
                Err(_) => Err(AppError::timeout("流式响应中断：超过 90 秒没有收到新数据"))?,
                Ok(None) => break,
                Ok(Some(Err(error))) => Err(net::classify_reqwest(&error))?,
                Ok(Some(Ok(chunk))) => {
                    for sse in parser.push(chunk.as_ref()) {
                        for event in translate(&sse, &mut state)? {
                            if let ChatEvent::Delta(_) = &event {
                                if first_delta_at.is_none() {
                                    first_delta_at = Some(started.elapsed().as_millis());
                                    log::info!("首 token 耗时 {}ms", first_delta_at.unwrap_or(0));
                                }
                            }
                            yield event;
                        }
                        if state.saw_done {
                            break 'outer;
                        }
                    }
                }
            }
        }

        for sse in parser.finish() {
            for event in translate(&sse, &mut state)? {
                yield event;
            }
        }

        log::info!(
            "Claude 流结束 reason={:?} 用时 {}ms",
            state.finish_reason,
            started.elapsed().as_millis()
        );
        yield ChatEvent::Done(DoneChunk {
            finish_reason: state.finish_reason.unwrap_or(FinishReason::Stop),
            usage: usage_of(&state),
        });
    })
}

fn usage_of(state: &StreamState) -> Option<TokenUsage> {
    if state.usage_seen {
        Some(TokenUsage::new(state.prompt_tokens, state.completion_tokens))
    } else {
        None
    }
}

#[async_trait::async_trait]
impl Provider for AnthropicProvider {
    fn spec(&self) -> &'static ProviderSpec {
        self.spec
    }

    async fn chat(&self, ctx: &ChatContext, req: &ChatRequest) -> Result<ChatStream, AppError> {
        let url = self.messages_url();
        let body = self.build_body(req);
        let mut last_error: Option<AppError> = None;

        for attempt in 0..=ctx.max_retries {
            if attempt > 0 {
                net::sleep_before_retry(
                    ctx.base_backoff_ms,
                    attempt - 1,
                    last_error.as_ref().and_then(|error| error.retry_after_ms),
                )
                .await;
                log::warn!(
                    "重试第 {}/{} 次 provider={} code={:?}",
                    attempt,
                    ctx.max_retries,
                    self.spec.id,
                    last_error.as_ref().map(|error| error.code)
                );
            }
            match self.send_stream_request(ctx, &url, &body).await {
                Ok(response) => {
                    log::info!(
                        "开始流式对话 provider={} model={} 重试次数={}",
                        self.spec.id,
                        req.model,
                        attempt
                    );
                    return Ok(stream_response(
                        response,
                        req.model.clone(),
                        ctx.cancel.clone(),
                    ));
                }
                Err(error) if error.retryable && attempt < ctx.max_retries => {
                    last_error = Some(error);
                }
                Err(error) => {
                    return Err(error.with_provider(self.spec.id, Some(req.model.as_str())))
                }
            }
        }

        Err(last_error
            .map(|error| error.with_provider(self.spec.id, Some(req.model.as_str())))
            .unwrap_or_else(|| AppError::internal("请求失败且没有保留错误信息")))
    }

    async fn validate_key(&self, ctx: &ChatContext, model: &str) -> Result<(), AppError> {
        let url = self.messages_url();
        let body = json!({
            "model": model,
            "max_tokens": 1,
            "stream": false,
            "messages": [{ "role": "user", "content": "ping" }],
        });

        let mut last_error: Option<AppError> = None;
        for attempt in 0..=ctx.max_retries {
            if attempt > 0 {
                net::sleep_before_retry(
                    ctx.base_backoff_ms,
                    attempt - 1,
                    last_error.as_ref().and_then(|error| error.retry_after_ms),
                )
                .await;
            }
            let builder = self.with_auth(ctx, ctx.client.post(&url)).json(&body);
            let outcome = tokio::time::timeout(net::REQUEST_TIMEOUT, builder.send()).await;
            let response = match outcome {
                Err(_) => {
                    return Err(AppError::timeout("连接测试超时（30 秒）").with_detail(url.clone()))
                }
                Ok(Err(error)) => {
                    let mapped = net::classify_reqwest(&error);
                    if mapped.retryable && attempt < ctx.max_retries {
                        last_error = Some(mapped);
                        continue;
                    }
                    return Err(mapped.with_provider(self.spec.id, Some(model)));
                }
                Ok(Ok(response)) => response,
            };

            let status = response.status();
            if status.is_success() {
                return Ok(());
            }
            let retry_after = net::parse_retry_after(response.headers());
            let text = response.text().await.unwrap_or_default();
            let mapped = net::classify_http(status.as_u16(), &text, retry_after);
            if mapped.retryable && attempt < ctx.max_retries {
                last_error = Some(mapped);
                continue;
            }
            return Err(mapped.with_provider(self.spec.id, Some(model)));
        }

        Err(last_error
            .map(|error| error.with_provider(self.spec.id, Some(model)))
            .unwrap_or_else(|| AppError::internal("连接测试失败且没有保留错误信息")))
    }
}

#[cfg(test)]
mod tests {
    use super::{map_anthropic_error, translate, StreamState};
    use crate::provider::sse::SseEvent;
    use crate::provider::types::{ChatEvent, FinishReason};

    fn event(name: &str, data: &str) -> SseEvent {
        SseEvent {
            event: Some(name.to_string()),
            data: data.to_string(),
        }
    }

    fn state() -> StreamState {
        StreamState {
            sequence: 0,
            model: "claude-sonnet-4-5".to_string(),
            finish_reason: None,
            prompt_tokens: 0,
            completion_tokens: 0,
            usage_seen: false,
            saw_done: false,
        }
    }

    #[test]
    fn translates_text_delta() {
        let mut stream_state = state();
        let events = translate(
            &event(
                "content_block_delta",
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"你好"}}"#,
            ),
            &mut stream_state,
        )
        .unwrap();
        assert_eq!(events.len(), 1);
        match &events[0] {
            ChatEvent::Delta(delta) => {
                assert_eq!(delta.content, "你好");
                assert_eq!(delta.sequence, 1);
                assert_eq!(delta.model, "claude-sonnet-4-5");
            }
            other => panic!("期望 delta，得到 {other:?}"),
        }
    }

    #[test]
    fn tracks_usage_and_stop_reason() {
        let mut stream_state = state();
        translate(
            &event(
                "message_start",
                r#"{"type":"message_start","message":{"usage":{"input_tokens":7}}}"#,
            ),
            &mut stream_state,
        )
        .unwrap();
        translate(
            &event(
                "message_delta",
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":9}}"#,
            ),
            &mut stream_state,
        )
        .unwrap();
        translate(
            &event("message_stop", r#"{"type":"message_stop"}"#),
            &mut stream_state,
        )
        .unwrap();
        assert_eq!(stream_state.prompt_tokens, 7);
        assert_eq!(stream_state.completion_tokens, 9);
        assert_eq!(stream_state.finish_reason, Some(FinishReason::Stop));
        assert!(stream_state.saw_done);
    }

    #[test]
    fn maps_overloaded_error_as_retryable() {
        let value: serde_json::Value = serde_json::from_str(
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
        )
        .unwrap();
        let error = map_anthropic_error(&value);
        assert!(error.retryable);
        assert_eq!(error.reason, crate::error::ErrorReason::ServerError);
    }

    #[test]
    fn maps_credit_balance_low() {
        let value: serde_json::Value = serde_json::from_str(
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API."}}"#,
        )
        .unwrap();
        let error = map_anthropic_error(&value);
        assert_eq!(
            error.code,
            crate::error::ProviderErrorCode::InsufficientBalance
        );
    }
}
