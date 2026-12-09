//! 适配层集成测试：用本机 TCP 假服务端模拟厂商接口，验证
//! - SSE 流式解析（OpenAI 兼容 / Anthropic 原生）
//! - key 走 Authorization / x-api-key 头
//! - 指数退避重试：5xx 重试、断连重试、认证失败/余额不足不重试
//!
//! 测试不访问外网。

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use futures_util::StreamExt;
use starchart_lib::error::{ErrorReason, ProviderErrorCode};
use starchart_lib::net;
use starchart_lib::provider::anthropic::AnthropicProvider;
use starchart_lib::provider::openai::OpenAiCompatProvider;
use starchart_lib::provider::registry;
use starchart_lib::provider::types::{
    ChatContext, ChatEvent, ChatMessage, ChatRequest, ChatStream, FinishReason, Provider, Role,
};

// ---------------------------------------------------------------------------
// 假厂商服务端
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct MockResponse {
    status: u16,
    content_type: &'static str,
    body: String,
    delay_ms: u64,
    close_without_response: bool,
}

impl MockResponse {
    fn json(status: u16, body: &str) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: body.to_string(),
            delay_ms: 0,
            close_without_response: false,
        }
    }

    fn sse(body: &str) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            body: body.to_string(),
            delay_ms: 0,
            close_without_response: false,
        }
    }

    fn close() -> Self {
        Self {
            status: 0,
            content_type: "",
            body: String::new(),
            delay_ms: 0,
            close_without_response: true,
        }
    }
}

#[derive(Clone, Debug)]
struct RecordedRequest {
    request_line: String,
    headers: String,
}

struct TestServer {
    base_url: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start(responses: Vec<MockResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定 127.0.0.1");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("local_addr");

        let responses = Arc::new(Mutex::new(VecDeque::from(responses)));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(AtomicBool::new(false));

        let loop_responses = responses.clone();
        let loop_requests = requests.clone();
        let loop_shutdown = shutdown.clone();
        let handle = thread::spawn(move || loop {
            if loop_shutdown.load(Ordering::Relaxed) {
                break;
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    let responses = loop_responses.clone();
                    let requests = loop_requests.clone();
                    thread::spawn(move || handle_connection(stream, responses, requests));
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            requests,
            shutdown,
            handle: Some(handle),
        }
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().expect("requests lock").clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn handle_connection(
    mut stream: TcpStream,
    responses: Arc<Mutex<VecDeque<MockResponse>>>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
) {
    // 测试基础设施：用 HTTP keep-alive 在同一连接上处理连续请求，让客户端连接池正常复用。
    // 不在每次响应后关连接——否则「服务端刚写完就关」会和客户端重试撞出 RST
    // （表现为 error sending request，是 provider_adapters 之前 flaky 的根因）。
    // Windows 的 accept() 会让新套接字继承监听套接字的 non-blocking 属性，
    // 不恢复阻塞模式时 read 会立刻返回 WSAEWOULDBLOCK(10035)，服务端提前关连接。
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buffer: Vec<u8> = Vec::new();
    let mut temp = [0u8; 4096];

    loop {
        // 1) 读满一个请求头（buffer 里可能已有上个请求之后的剩余字节）
        let header_end = loop {
            if let Some(position) = find_subsequence(&buffer, b"\r\n\r\n") {
                break position + 4;
            }
            if buffer.len() > 1 << 20 {
                return;
            }
            match stream.read(&mut temp) {
                Ok(0) => return,
                Ok(read) => buffer.extend_from_slice(&temp[..read]),
                Err(_) => return,
            }
        };

        let header_text = String::from_utf8_lossy(&buffer[..header_end]).to_string();
        let content_length = header_text
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name.eq_ignore_ascii_case("content-length") {
                    value.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);

        // 2) 读满 body
        let mut body_read = buffer.len() - header_end;
        while body_read < content_length {
            match stream.read(&mut temp) {
                Ok(0) => return,
                Ok(read) => {
                    buffer.extend_from_slice(&temp[..read]);
                    body_read += read;
                }
                Err(_) => return,
            }
        }

        // 3) 消费本请求，剩余字节留给下一个 keep-alive 请求
        let consumed = header_end + content_length;
        buffer.drain(..consumed);

        let request_line = header_text.lines().next().unwrap_or("").to_string();
        requests.lock().expect("requests lock").push(RecordedRequest {
            request_line,
            headers: header_text.clone(),
        });

        let response = responses
            .lock()
            .expect("responses lock")
            .pop_front()
            .unwrap_or_else(|| MockResponse::json(500, r#"{"error":{"message":"unexpected request"}}"#));

        if response.delay_ms > 0 {
            thread::sleep(Duration::from_millis(response.delay_ms));
        }
        if response.close_without_response {
            return; // 直接断开，模拟网络中断
        }

        let status_text = match response.status {
            200 => "OK",
            401 => "Unauthorized",
            402 => "Payment Required",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            503 => "Service Unavailable",
            _ => "OK",
        };
        let raw = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
            response.status,
            status_text,
            response.content_type,
            response.body.len(),
            response.body
        );
        if stream.write_all(raw.as_bytes()).is_err() {
            return;
        }
        let _ = stream.flush();
        // 继续循环：等待同一连接上的下一个请求（客户端关闭时 read 返回 0 退出）
    }
}

// ---------------------------------------------------------------------------
// 测试辅助
// ---------------------------------------------------------------------------

fn openai_provider(base_url: &str) -> OpenAiCompatProvider {
    let spec = registry::spec("deepseek").expect("deepseek 注册表");
    OpenAiCompatProvider::new(spec, base_url.to_string())
}

fn anthropic_provider(base_url: &str) -> AnthropicProvider {
    let spec = registry::spec("anthropic").expect("anthropic 注册表");
    AnthropicProvider::new(spec, base_url.to_string())
}

fn context(api_key: &str) -> ChatContext {
    let mut ctx = ChatContext::new(net::build_client().expect("http client"), api_key.to_string(), None);
    ctx.base_backoff_ms = 5; // 让测试跑得快
    ctx
}

fn chat_request(model: &str, provider_id: &str) -> ChatRequest {
    ChatRequest {
        provider_id: provider_id.to_string(),
        model: model.to_string(),
        messages: vec![ChatMessage {
            role: Role::User,
            content: "你好".to_string(),
        }],
        system: None,
        temperature: None,
        max_tokens: None,
    }
}

async fn drain(stream: ChatStream) -> Vec<ChatEvent> {
    let mut stream = stream;
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.expect("流式事件不应报错"));
    }
    events
}

const OPENAI_SSE_OK: &str = concat!(
    "data: {\"choices\":[{\"delta\":{\"content\":\"你\"},\"finish_reason\":null}]}\n\n",
    "data: {\"choices\":[{\"delta\":{\"content\":\"好\"},\"finish_reason\":null}]}\n\n",
    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n",
    "data: [DONE]\n\n",
);

const ANTHROPIC_SSE_OK: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5}}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

// ---------------------------------------------------------------------------
// OpenAI 兼容
// ---------------------------------------------------------------------------

#[tokio::test]
async fn openai_streams_text_usage_and_done() {
    let server = TestServer::start(vec![MockResponse::sse(OPENAI_SSE_OK)]);
    let provider = openai_provider(&server.base_url);
    let ctx = context("sk-test-key-1234567890");
    let stream = provider
        .chat(&ctx, &chat_request("deepseek-chat", "deepseek"))
        .await
        .expect("发起流式请求");
    let events = drain(stream).await;

    let deltas: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Delta(delta) => Some(delta.content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, vec!["你", "好"]);
    assert!(matches!(events.last(), Some(ChatEvent::Done(done)) if done.finish_reason == FinishReason::Stop));
    let done = match events.last() {
        Some(ChatEvent::Done(done)) => done,
        other => panic!("最后一条应该是 done，得到 {other:?}"),
    };
    let usage = done.usage.as_ref().expect("done 里应带 usage");
    assert_eq!(usage.prompt_tokens, 3);
    assert_eq!(usage.completion_tokens, 2);
    assert_eq!(usage.total_tokens, 5);

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].request_line.starts_with("POST /chat/completions"));
    assert!(
        requests[0].headers.to_lowercase().contains("authorization: bearer sk-test-key-1234567890"),
        "key 应该只通过 Rust 层的 Authorization 头发送"
    );
}

#[tokio::test]
async fn openai_does_not_retry_auth_error() {
    let server = TestServer::start(vec![MockResponse::json(
        401,
        r#"{"error":{"message":"Incorrect API key provided","type":"invalid_request_error"}}"#,
    )]);
    let provider = openai_provider(&server.base_url);
    let error = provider
        .chat(&context("sk-wrong-key-000000"), &chat_request("deepseek-chat", "deepseek"))
        .await
        .err()
        .expect("错误 key 应该报错");
    assert_eq!(error.code, ProviderErrorCode::AuthFailed);
    assert_eq!(error.reason, ErrorReason::AuthFailed);
    assert!(!error.retryable);
    assert_eq!(server.requests().len(), 1, "认证失败不应重试");
}

#[tokio::test]
async fn openai_maps_insufficient_balance() {
    let server = TestServer::start(vec![MockResponse::json(
        402,
        r#"{"error":{"message":"Insufficient Balance","type":"unknown_error","code":"invalid_request_error"}}"#,
    )]);
    let provider = openai_provider(&server.base_url);
    let error = provider
        .chat(&context("sk-broke-key-000000"), &chat_request("deepseek-chat", "deepseek"))
        .await
        .err()
        .expect("余额不足应该报错");
    assert_eq!(error.code, ProviderErrorCode::InsufficientBalance);
    assert_eq!(error.reason, ErrorReason::InsufficientBalance);
    assert!(!error.retryable, "余额不足不应自动重试");
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn openai_retries_5xx_then_succeeds() {
    let server = TestServer::start(vec![
        MockResponse::json(500, r#"{"error":{"message":"internal"}}"#),
        MockResponse::json(503, "overloaded"),
        MockResponse::sse(OPENAI_SSE_OK),
    ]);
    let provider = openai_provider(&server.base_url);
    let stream = provider
        .chat(&context("sk-test-key-1234567890"), &chat_request("deepseek-chat", "deepseek"))
        .await
        .expect("重试后应该成功");
    let events = drain(stream).await;
    assert!(events.iter().any(|event| matches!(event, ChatEvent::Delta(_))));
    assert_eq!(server.requests().len(), 3, "首次 + 2 次重试");
}

#[tokio::test]
async fn openai_retries_network_cut_then_succeeds() {
    let server = TestServer::start(vec![MockResponse::close(), MockResponse::sse(OPENAI_SSE_OK)]);
    let provider = openai_provider(&server.base_url);
    let stream = provider
        .chat(&context("sk-test-key-1234567890"), &chat_request("deepseek-chat", "deepseek"))
        .await
        .expect("断连后重试应该成功");
    let events = drain(stream).await;
    assert!(events.iter().any(|event| matches!(event, ChatEvent::Delta(_))));
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn openai_gives_up_after_two_retries() {
    let mut responses = vec![MockResponse::json(500, "boom")];
    responses.push(MockResponse::json(500, "boom"));
    responses.push(MockResponse::json(500, "boom"));
    responses.push(MockResponse::sse(OPENAI_SSE_OK)); // 不应被用到
    let server = TestServer::start(responses);
    let provider = openai_provider(&server.base_url);
    let error = provider
        .chat(&context("sk-test-key-1234567890"), &chat_request("deepseek-chat", "deepseek"))
        .await
        .err()
        .expect("三次都失败应该报错");
    assert_eq!(error.code, ProviderErrorCode::Unknown);
    assert_eq!(error.reason, ErrorReason::ServerError);
    assert_eq!(server.requests().len(), 3);
}

#[tokio::test]
async fn openai_validate_key_hits_models_endpoint() {
    let server = TestServer::start(vec![MockResponse::json(200, r#"{"data":[{"id":"deepseek-chat"}]}"#)]);
    let provider = openai_provider(&server.base_url);
    provider
        .validate_key(&context("sk-test-key-1234567890"), "deepseek-chat")
        .await
        .expect("key 校验应该通过");
    let requests = server.requests();
    assert!(requests[0].request_line.starts_with("GET /models"));
}

#[tokio::test]
async fn openai_validate_key_reports_auth_failure() {
    let server = TestServer::start(vec![MockResponse::json(401, r#"{"error":{"message":"bad key"}}"#)]);
    let provider = openai_provider(&server.base_url);
    let error = provider
        .validate_key(&context("sk-bad-key-000000000"), "deepseek-chat")
        .await
        .expect_err("坏 key 应该失败");
    assert_eq!(error.code, ProviderErrorCode::AuthFailed);
}

// ---------------------------------------------------------------------------
// Anthropic 原生
// ---------------------------------------------------------------------------

#[tokio::test]
async fn anthropic_streams_text_usage_and_done() {
    let server = TestServer::start(vec![MockResponse::sse(ANTHROPIC_SSE_OK)]);
    let provider = anthropic_provider(&server.base_url);
    let ctx = context("sk-ant-test-key-1234567890");
    let stream = provider
        .chat(&ctx, &chat_request("claude-sonnet-4-5", "anthropic"))
        .await
        .expect("发起流式请求");
    let events = drain(stream).await;

    let deltas: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Delta(delta) => Some(delta.content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, vec!["Hi"]);
    let done = match events.last() {
        Some(ChatEvent::Done(done)) => done,
        other => panic!("最后一条应该是 done，得到 {other:?}"),
    };
    assert_eq!(done.finish_reason, FinishReason::Stop);
    let usage = done.usage.as_ref().expect("done 里应带 usage");
    assert_eq!(usage.prompt_tokens, 5);
    assert_eq!(usage.completion_tokens, 2);
    assert_eq!(usage.total_tokens, 7);

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].request_line.starts_with("POST /v1/messages"));
    assert!(requests[0].headers.to_lowercase().contains("x-api-key: sk-ant-test-key-1234567890"));
    assert!(requests[0].headers.to_lowercase().contains("anthropic-version: 2023-06-01"));
}

#[tokio::test]
async fn anthropic_maps_overloaded_as_retryable_server_error() {
    let server = TestServer::start(vec![MockResponse::json(
        529,
        r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
    )]);
    let provider = anthropic_provider(&server.base_url);
    let error = provider
        .chat(&context("sk-ant-test-key-1234567890"), &chat_request("claude-sonnet-4-5", "anthropic"))
        .await
        .err()
        .expect("过载应该报错");
    assert_eq!(error.code, ProviderErrorCode::Unknown);
    assert_eq!(error.reason, ErrorReason::ServerError);
    assert!(error.retryable);
    assert_eq!(server.requests().len(), 3, "529 会重试到上限");
}
