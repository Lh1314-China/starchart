//! OpenAI 兼容协议适配器。
//!
//! 覆盖：DeepSeek / Kimi / 千问(DashScope 兼容模式) / 豆包(方舟兼容模式) /
//! Grok(xAI) / OpenAI / 本地 Ollama。
//!
//! 协议差异说明：
//! - 流式响应统一是 SSE，`data: {...}`，结束发 `data: [DONE]`（Ollama 也发）。
//! - 余额不足各家状态码不同：DeepSeek 用 402，OpenAI 用 429 + insufficient_quota，
//!   统一由 `net::classify_http` 归为 INSUFFICIENT_BALANCE。

use std::time::Instant;

use async_stream::try_stream;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::error::AppError;
use crate::net;
use crate::provider::sse::{SseEvent, SseParser};
use crate::provider::types::*;

pub struct OpenAiCompatProvider {
    spec: &'static ProviderSpec,
    base_url: String,
}

impl OpenAiCompatProvider {
    pub fn new(spec: &'static ProviderSpec, base_url: String) -> Self {
        Self { spec, base_url }
    }

    fn chat_url(&self) -> String {
        net::join_url(&self.base_url, "chat/completions")
    }

    fn models_url(&self) -> String {
        net::join_url(&self.base_url, "models")
    }

    fn with_auth(&self, ctx: &ChatContext, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if self.spec.requires_key && !ctx.api_key.is_empty() {
            builder.bearer_auth(&ctx.api_key)
        } else {
            builder
        }
    }

    fn build_body(&self, req: &ChatRequest) -> Value {
        let mut messages: Vec<Value> = Vec::new();
        if let Some(system) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
            messages.push(json!({ "role": "system", "content": system }));
        }
        for message in &req.messages {
            messages.push(json!({ "role": message.role.as_str(), "content": message.content }));
        }

        let mut body = json!({
            "model": req.model,
            "messages": messages,
            "stream": true,
        });
        if let Some(temperature) = req.temperature {
            body["temperature"] = json!(temperature);
        }
        if let Some(max_tokens) = req.max_tokens {
            body["max_tokens"] = json!(max_tokens);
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
                return Err(AppError::timeout("等待厂商响应超时（30 秒）")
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

    async fn probe_models(&self, ctx: &ChatContext) -> Result<(), AppError> {
        let url = self.models_url();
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
            let builder = self
                .with_auth(ctx, ctx.client.get(&url))
                .header("accept", "application/json");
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
                    return Err(mapped);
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
            // 少数厂商没有 /models（或禁用），退化成最小对话探测。
            if status.as_u16() == 404 || status.as_u16() == 405 {
                log::info!(
                    "provider={} 的 /models 不可用（HTTP {}），改用最小对话探测",
                    self.spec.id,
                    status.as_u16()
                );
                return self.probe_chat(ctx).await;
            }
            if mapped.retryable && attempt < ctx.max_retries {
                last_error = Some(mapped);
                continue;
            }
            return Err(mapped);
        }

        Err(last_error.unwrap_or_else(|| AppError::internal("连接测试失败且没有保留错误信息")))
    }

    async fn probe_chat(&self, ctx: &ChatContext) -> Result<(), AppError> {
        let model = self
            .spec
            .models
            .first()
            .map(|(id, _)| (*id).to_string())
            .unwrap_or_default();
        if model.is_empty() {
            return Err(AppError::config("该厂商没有内置模型，无法做连接测试")
                .with_hint("先在对话页手动输入模型名再测试"));
        }
        let url = self.chat_url();
        let body = json!({
            "model": model,
            "messages": [{ "role": "user", "content": "ping" }],
            "max_tokens": 1,
            "stream": false,
        });
        let builder = self.with_auth(ctx, ctx.client.post(&url)).json(&body);
        let outcome = tokio::time::timeout(net::REQUEST_TIMEOUT, builder.send()).await;
        let response = match outcome {
            Err(_) => return Err(AppError::timeout("连接测试超时（30 秒）")),
            Ok(Err(error)) => return Err(net::classify_reqwest(&error)),
            Ok(Ok(response)) => response,
        };
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let retry_after = net::parse_retry_after(response.headers());
        let text = response.text().await.unwrap_or_default();
        Err(net::classify_http(status.as_u16(), &text, retry_after))
    }
}

/// 流解析状态（对齐 B3：delta 带 sequence/model，done 带 finishReason/usage）。
struct StreamState {
    sequence: u64,
    model: String,
    finish_reason: Option<FinishReason>,
    usage: Option<TokenUsage>,
    saw_done: bool,
}

/// 把一条 SSE 事件翻译成对外的流事件（原样的错误会中止流）。
fn translate(event: &SseEvent, state: &mut StreamState) -> Result<Vec<ChatEvent>, AppError> {
    let data = event.data.trim();
    if data.is_empty() {
        return Ok(vec![]);
    }
    if data == "[DONE]" {
        state.saw_done = true;
        return Ok(vec![]);
    }

    let value: Value = match serde_json::from_str(data) {
        Ok(value) => value,
        Err(error) => {
            log::debug!("忽略非 JSON 的 SSE data（{}）：{}", error, truncate(data));
            return Ok(vec![]);
        }
    };

    if let Some(error) = value.get("error") {
        let text = error.to_string();
        return Err(net::classify_http(400, &text, None)
            .with_detail(net::extract_message(&text)));
    }

    let mut events = Vec::new();
    if let Some(choices) = value.get("choices").and_then(Value::as_array) {
        for choice in choices {
            if let Some(delta) = choice.get("delta") {
                if let Some(text) = delta.get("content").and_then(Value::as_str) {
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
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                if !reason.is_empty() {
                    state.finish_reason = Some(FinishReason::from_openai(reason));
                }
            }
        }
    }

    if let Some(usage) = value.get("usage").filter(|usage| !usage.is_null()) {
        let prompt_tokens = usage
            .get("prompt_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        let completion_tokens = usage
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        state.usage = Some(TokenUsage::new(prompt_tokens, completion_tokens));
    }

    Ok(events)
}

fn truncate(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars().take(200) {
        out.push(ch);
    }
    out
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
            usage: None,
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
                            usage: state.usage.clone(),
                        });
                        return;
                    }
                    next = tokio::time::timeout(net::STREAM_IDLE_TIMEOUT, bytes.next()) => next,
                }
            };

            match next {
                Err(_) => Err(AppError::timeout("流式响应中断：超过 90 秒没有收到新数据")
                    .with_provider(state.model.clone(), Some(state.model.as_str())))?,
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

        // 收尾：处理没有以空行结束的残余事件。
        for sse in parser.finish() {
            for event in translate(&sse, &mut state)? {
                yield event;
            }
        }

        log::info!(
            "流结束 reason={:?} 用时 {}ms",
            state.finish_reason,
            started.elapsed().as_millis()
        );
        yield ChatEvent::Done(DoneChunk {
            finish_reason: state.finish_reason.unwrap_or(FinishReason::Stop),
            usage: state.usage,
        });
    })
}

#[async_trait::async_trait]
impl Provider for OpenAiCompatProvider {
    fn spec(&self) -> &'static ProviderSpec {
        self.spec
    }

    async fn chat(&self, ctx: &ChatContext, req: &ChatRequest) -> Result<ChatStream, AppError> {
        let url = self.chat_url();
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
                    "重试第 {}/{} 次 provider={} code={:?} reason={:?}",
                    attempt,
                    ctx.max_retries,
                    self.spec.id,
                    last_error.as_ref().map(|error| error.code),
                    last_error.as_ref().map(|error| error.reason)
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
                    return Err(error
                        .with_provider(self.spec.id, Some(req.model.as_str())))
                }
            }
        }

        Err(last_error
            .map(|error| error.with_provider(self.spec.id, Some(req.model.as_str())))
            .unwrap_or_else(|| AppError::internal("请求失败且没有保留错误信息")))
    }

    async fn validate_key(&self, ctx: &ChatContext, _model: &str) -> Result<(), AppError> {
        self.probe_models(ctx)
            .await
            .map_err(|error| error.with_provider(self.spec.id, None))
    }
}

#[cfg(test)]
mod tests {
    use super::{translate, StreamState};
    use crate::provider::sse::SseEvent;
    use crate::provider::types::{ChatEvent, FinishReason};

    fn state() -> StreamState {
        StreamState {
            sequence: 0,
            model: "deepseek-chat".to_string(),
            finish_reason: None,
            usage: None,
            saw_done: false,
        }
    }

    fn event(data: &str) -> SseEvent {
        SseEvent {
            event: None,
            data: data.to_string(),
        }
    }

    #[test]
    fn translates_delta_with_sequence() {
        let mut stream_state = state();
        let events = translate(
            &event(r#"{"choices":[{"delta":{"content":"你好"},"finish_reason":null}]}"#),
            &mut stream_state,
        )
        .unwrap();
        assert_eq!(events.len(), 1);
        match &events[0] {
            ChatEvent::Delta(delta) => {
                assert_eq!(delta.content, "你好");
                assert_eq!(delta.sequence, 1);
                assert_eq!(delta.model, "deepseek-chat");
            }
            other => panic!("期望 delta，得到 {other:?}"),
        }
        assert!(!stream_state.saw_done);
    }

    #[test]
    fn translates_done_marker() {
        let mut stream_state = state();
        let events = translate(&event("[DONE]"), &mut stream_state).unwrap();
        assert!(events.is_empty());
        assert!(stream_state.saw_done);
    }

    #[test]
    fn translates_finish_reason_and_usage() {
        let mut stream_state = state();
        translate(
            &event(
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":34}}"#,
            ),
            &mut stream_state,
        )
        .unwrap();
        assert_eq!(stream_state.finish_reason, Some(FinishReason::Stop));
        let usage = stream_state.usage.expect("usage");
        assert_eq!(usage.prompt_tokens, 12);
        assert_eq!(usage.completion_tokens, 34);
        assert_eq!(usage.total_tokens, 46);
    }

    #[test]
    fn maps_balance_error_in_stream() {
        let mut stream_state = state();
        let err = translate(
            &event(r#"{"error":{"message":"Insufficient Balance"}}"#),
            &mut stream_state,
        )
        .unwrap_err();
        assert_eq!(
            err.code,
            crate::error::ProviderErrorCode::InsufficientBalance
        );
    }

    #[test]
    fn ignores_non_json_data() {
        let mut stream_state = state();
        let events = translate(&event("hello"), &mut stream_state).unwrap();
        assert!(events.is_empty());
    }
}
