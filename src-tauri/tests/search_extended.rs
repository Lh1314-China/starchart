//! 接入层 v3 扩展免费源（Crossref / arXiv / Semantic Scholar / DBLP）集成测试。
//!
//! 全部离线：解析断言用 `tests/fixtures/extended/` 下的真实/契约样例；HTTP 行为
//! （请求头、状态码、429、空结果）用本机 TCP 假服务端捕获，不访问外网。

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use starchart_lib::net;
use starchart_lib::search::arxiv::{
    build_query as arxiv_build_query, hit_from_item as arxiv_hit_from_item, parse_arxiv_feed,
};
use starchart_lib::search::crossref::{
    hit_from_item as crossref_hit_from_item, license_from_url, parse_crossref_item,
    parse_crossref_response,
};
use starchart_lib::search::dblp::{
    hit_from_item as dblp_hit_from_item, parse_dblp_item, parse_dblp_response,
};
use starchart_lib::search::semanticscholar::{
    hit_from_item as s2_hit_from_item, parse_s2_429, parse_s2_item, parse_s2_response,
};
use starchart_lib::search::types::{
    HitSidecar, LicenseCode, SearchHit, SearchOptions, SearchQuery, SourceId, SourceState,
};

const CROSSREF_ITEMS: &str = include_str!("fixtures/extended/crossref_items.json");
const CROSSREF_EMPTY: &str = include_str!("fixtures/extended/crossref_empty.json");
const ARXIV_FEED: &str = include_str!("fixtures/extended/arxiv_feed.xml");
const ARXIV_EMPTY: &str = include_str!("fixtures/extended/arxiv_empty.xml");
const ARXIV_MALFORMED: &str = include_str!("fixtures/extended/arxiv_malformed.xml");
const S2_SEARCH: &str = include_str!("fixtures/extended/s2_search.json");
const S2_429: &str = include_str!("fixtures/extended/s2_429.json");
const DBLP_SEARCH: &str = include_str!("fixtures/extended/dblp_search.json");
const DBLP_EMPTY: &str = include_str!("fixtures/extended/dblp_empty.json");

const RETRIEVED_AT: &str = "2026-12-09T01:00:00Z";
const CROSSREF_CC_BY_DOI: &str = "10.3389/fonc.2025.1665239";
const CROSSREF_CC_BY_URL: &str = "https://creativecommons.org/licenses/by/4.0/";

// ---------------------------------------------------------------------------
// 本机假服务端（照 tests/provider_adapters.rs 的 TestServer 简化）
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct MockResponse {
    status: u16,
    content_type: &'static str,
    body: String,
    headers: Vec<(String, String)>,
}

impl MockResponse {
    fn json(status: u16, body: &str) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: body.to_string(),
            headers: Vec::new(),
        }
    }

    fn xml(body: &str) -> Self {
        Self {
            status: 200,
            content_type: "application/atom+xml; charset=utf-8",
            body: body.to_string(),
            headers: Vec::new(),
        }
    }

    fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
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
    // Windows 的 accept() 会让新套接字继承监听套接字的 non-blocking 属性。
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buffer: Vec<u8> = Vec::new();
    let mut temp = [0u8; 4096];

    loop {
        let header_end = loop {
            if let Some(position) = find_subsequence(&buffer, b"\r\n\r\n") {
                break position + 4;
            }
            match stream.read(&mut temp) {
                Ok(0) => return,
                Ok(read) => buffer.extend_from_slice(&temp[..read]),
                Err(_) => return,
            }
        };

        let header_text = String::from_utf8_lossy(&buffer[..header_end]).to_string();
        buffer.drain(..header_end);
        let request_line = header_text.lines().next().unwrap_or("").to_string();
        requests.lock().expect("requests lock").push(RecordedRequest {
            request_line,
            headers: header_text.clone(),
        });

        let response = responses
            .lock()
            .expect("responses lock")
            .pop_front()
            .unwrap_or_else(|| MockResponse::json(500, r#"{"error":"unexpected request"}"#));

        let status_text = match response.status {
            200 => "OK",
            202 => "Accepted",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            503 => "Service Unavailable",
            _ => "OK",
        };
        let extra_headers: String = response
            .headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}\r\n"))
            .collect();
        let raw = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n{}Connection: keep-alive\r\n\r\n{}",
            response.status,
            status_text,
            response.content_type,
            response.body.len(),
            extra_headers,
            response.body
        );
        if stream.write_all(raw.as_bytes()).is_err() {
            return;
        }
        let _ = stream.flush();
    }
}

// ---------------------------------------------------------------------------
// 测试辅助
// ---------------------------------------------------------------------------

fn client() -> reqwest::Client {
    net::build_client().expect("http client")
}

fn sample_query(text: &str) -> SearchQuery {
    SearchQuery {
        text: text.to_string(),
        expanded: Vec::new(),
        date_from: None,
        date_to: None,
        limit_per_source: Some(10),
    }
}

fn fast_options() -> SearchOptions {
    SearchOptions {
        per_source_timeout: Duration::from_secs(5),
        total_budget: Duration::from_secs(10),
        // 测试里不重试，避免退避 sleep 拖慢用例。
        max_retries: 0,
        limit_per_source: 10,
        tool: "starchart".to_string(),
        email: String::new(),
        openalex_key: None,
        semanticscholar_key: None,
        selected_sources: SourceId::extended().to_vec(),
    }
}

fn endpoint(server: &TestServer, path: &str) -> String {
    format!("{}{}", server.base_url, path)
}

/// 8 字段非空约束（B1 §3.1）。
fn assert_hit_shape(hit: &SearchHit, source: SourceId, id_prefix: &str) {
    assert_eq!(hit.source, source, "source 不符：{hit:?}");
    assert!(
        hit.id.starts_with(id_prefix) && hit.id.len() > id_prefix.len(),
        "id 前缀必须是 {id_prefix}：{}",
        hit.id
    );
    assert!(!hit.title.trim().is_empty(), "title 不能为空：{}", hit.id);
    assert!(
        hit.year.is_none() || (1500..=2200).contains(&hit.year.unwrap()),
        "year 越界：{:?}（{}）",
        hit.year,
        hit.id
    );
    assert!(
        hit.url.starts_with("http://") || hit.url.starts_with("https://"),
        "url 必须是 http(s)：{}",
        hit.url
    );
    assert!(!hit.snippet.trim().is_empty(), "snippet 不能为空：{}", hit.id);
    assert!(
        !hit.snippet.contains('\n') && !hit.snippet.contains('\r'),
        "snippet 必须是压缩后的单行：{}",
        hit.id
    );
    assert!(
        hit.retrieved_at.len() >= 20 && hit.retrieved_at.ends_with('Z'),
        "retrieved_at 应为 RFC3339 UTC：{}",
        hit.retrieved_at
    );
    assert!(!hit.license.as_str().is_empty());
}

/// sidecar 与 hits 一一对应，hit_id 对得上。
fn assert_sidecars_aligned(hits: &[SearchHit], sidecars: &[HitSidecar]) {
    assert_eq!(hits.len(), sidecars.len(), "hits 与 sidecars 数量必须一致");
    for (hit, sidecar) in hits.iter().zip(sidecars.iter()) {
        assert_eq!(hit.id, sidecar.hit_id, "sidecar.hit_id 必须等于 hit.id");
    }
}

fn crossref_item(doi: &str) -> starchart_lib::search::crossref::CrossrefItem {
    let page = parse_crossref_response(CROSSREF_ITEMS).expect("Crossref fixture 应可解析");
    let value = page
        .items
        .iter()
        .find(|item| item.get("DOI").and_then(|raw| raw.as_str()) == Some(doi))
        .unwrap_or_else(|| panic!("fixture 里应有 DOI={doi}"));
    parse_crossref_item(value).expect("Crossref 记录应可解析")
}

// ---------------------------------------------------------------------------
// Crossref
// ---------------------------------------------------------------------------

#[test]
fn crossref_parses_items_with_doi_year_and_license() {
    let page = parse_crossref_response(CROSSREF_ITEMS).expect("Crossref fixture 应可解析");
    assert_eq!(page.total_results, Some(2));
    assert_eq!(page.items.len(), 2);

    let item = crossref_item(CROSSREF_CC_BY_DOI);
    assert_eq!(item.year, Some(2026), "年份取 issued.date-parts[0][0]");
    assert_eq!(item.license, LicenseCode::CcBy);
    assert_eq!(item.license_url.as_deref(), Some(CROSSREF_CC_BY_URL));
    assert_eq!(item.journal.as_deref(), Some("Frontiers in Oncology"));
    assert_eq!(item.work_type.as_deref(), Some("journal-article"));
    let authors = item.authors_short.as_deref().expect("应拼出作者短列表");
    assert!(authors.contains("Xu Y"), "作者短列表格式不对：{authors}");
    assert!(authors.ends_with("et al."), "3+ 作者应以 et al. 结尾：{authors}");

    let (hit, sidecar) = crossref_hit_from_item(&item, RETRIEVED_AT);
    assert_eq!(hit.id, format!("crossref:{CROSSREF_CC_BY_DOI}"));
    assert_eq!(hit.url, format!("https://doi.org/{CROSSREF_CC_BY_DOI}"));
    assert_eq!(sidecar.doi.as_deref(), Some(CROSSREF_CC_BY_DOI));
    assert_eq!(sidecar.journal.as_deref(), Some("Frontiers in Oncology"));
    assert_eq!(sidecar.license_raw.as_deref(), Some(CROSSREF_CC_BY_URL));
    assert_eq!(sidecar.data_license.as_deref(), Some(CROSSREF_CC_BY_URL));
    assert_hit_shape(&hit, SourceId::Crossref, "crossref:");
    assert_sidecars_aligned(std::slice::from_ref(&hit), std::slice::from_ref(&sidecar));

    // 非 CC 授权（by-nc-nd）也要能推断；无摘要条目走标题回退。
    let ncnd = crossref_item("10.1186/s12967-025-07244-1");
    assert_eq!(ncnd.license, LicenseCode::CcByNcNd);
    assert!(ncnd.snippet.contains("（Crossref 无摘要）"));
    assert!(ncnd.snippet.chars().count() <= 120 + "（Crossref 无摘要）".chars().count());
}

#[test]
fn crossref_jats_abstract_is_stripped_and_truncated() {
    let item = crossref_item(CROSSREF_CC_BY_DOI);
    assert!(
        !item.snippet.contains("<jats:"),
        "snippet 必须去掉 JATS 标签：{}",
        item.snippet
    );
    assert!(
        item.snippet.starts_with("Immune checkpoint inhibitors"),
        "摘要正文应原样保留：{}",
        item.snippet
    );
    assert!(
        item.snippet.chars().count() <= 320,
        "snippet 必须 ≤320 字符，实际 {}",
        item.snippet.chars().count()
    );
    assert!(item.snippet.ends_with('…'), "长摘要应按句界截断并补省略号");
}

#[test]
fn crossref_license_url_inference_covers_cc_variants() {
    assert_eq!(
        license_from_url(Some("https://creativecommons.org/licenses/by/4.0/")),
        LicenseCode::CcBy
    );
    assert_eq!(
        license_from_url(Some("https://creativecommons.org/licenses/by-nc/4.0/")),
        LicenseCode::CcByNc
    );
    assert_eq!(
        license_from_url(Some("https://creativecommons.org/licenses/by-nc-nd/4.0")),
        LicenseCode::CcByNcNd
    );
    assert_eq!(
        license_from_url(Some("https://creativecommons.org/publicdomain/zero/1.0/")),
        LicenseCode::Cc0
    );
    assert_eq!(
        license_from_url(Some("https://www.elsevier.com/tdm/userlicense/1.0/")),
        LicenseCode::Unknown
    );
    assert_eq!(license_from_url(None), LicenseCode::Unknown);
}

#[tokio::test]
async fn crossref_adapter_skips_item_without_title_but_keeps_other() {
    let body = r#"{"status":"ok","message-type":"work-list","message-version":"1.0.0",
        "message":{"total-results":2,"items":[
          {"DOI":"10.1000/xyz","title":["A good title"],"issued":{"date-parts":[[2024]]},
           "container-title":["Test Journal"],"type":"journal-article"},
          {"DOI":"10.1000/no-title","issued":{"date-parts":[[2023]]},"type":"journal-article"}
        ]}}"#;
    let server = TestServer::start(vec![MockResponse::json(200, body)]);
    let options = fast_options();
    let result = starchart_lib::search::crossref::search_at(
        &client(),
        &sample_query("immune checkpoint"),
        &options,
        &endpoint(&server, "/works"),
    )
    .await;

    assert_eq!(result.status.source, SourceId::Crossref);
    assert_eq!(result.status.state, SourceState::Ok);
    assert_eq!(result.status.hits, 2, "hits 取 message.total-results");
    assert!(result.status.hits_known);
    assert_eq!(result.status.returned, 1);
    assert_eq!(result.hits.len(), 1);
    assert_sidecars_aligned(&result.hits, &result.sidecars);
    assert_hit_shape(&result.hits[0], SourceId::Crossref, "crossref:");
    assert!(
        result.status.note.as_deref().unwrap_or_default().contains("跳过 1 条"),
        "note 应说明跳过的条目：{:?}",
        result.status.note
    );

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].request_line.contains("query.bibliographic="),
        "请求行应带 query.bibliographic：{}",
        requests[0].request_line
    );
    assert!(
        requests[0].request_line.starts_with("GET /works?"),
        "请求行不对：{}",
        requests[0].request_line
    );
}

#[tokio::test]
async fn crossref_empty_items_is_empty_state() {
    let server = TestServer::start(vec![MockResponse::json(200, CROSSREF_EMPTY)]);
    let options = fast_options();
    let result = starchart_lib::search::crossref::search_at(
        &client(),
        &sample_query("zzzznotarealqueryqqqzzz"),
        &options,
        &endpoint(&server, "/works"),
    )
    .await;

    assert_eq!(result.status.state, SourceState::Empty);
    assert_eq!(result.status.hits, 0);
    assert!(result.status.hits_known);
    assert_eq!(result.status.returned, 0);
    assert!(result.hits.is_empty());
    assert!(result.sidecars.is_empty());
}

#[tokio::test]
async fn crossref_429_reports_rate_limited_with_retry_after() {
    let server = TestServer::start(vec![MockResponse::json(429, "Too Many Requests")
        .with_header("Retry-After", "7")]);
    let options = fast_options();
    let result = starchart_lib::search::crossref::search_at(
        &client(),
        &sample_query("immune checkpoint"),
        &options,
        &endpoint(&server, "/works"),
    )
    .await;

    assert_eq!(result.status.state, SourceState::RateLimited);
    assert_eq!(result.status.http_status, Some(429));
    assert_eq!(result.status.retry_after_sec, Some(7));
    assert!(result.hits.is_empty(), "限流时不得返回半截命中");
    let note = result.status.note.as_deref().unwrap_or_default();
    assert!(note.contains("限流"), "限流文案应说明原因：{note}");
    assert!(note.contains('7'), "限流文案应带上恢复秒数：{note}");
}

#[tokio::test]
async fn crossref_retries_5xx_then_succeeds() {
    // 私有 sender 复刻 util 的重试语义：5xx 重试一次后成功。
    let server = TestServer::start(vec![
        MockResponse::json(500, "upstream boom"),
        MockResponse::json(200, CROSSREF_EMPTY),
    ]);
    let mut options = fast_options();
    options.max_retries = 1;
    let result = starchart_lib::search::crossref::search_at(
        &client(),
        &sample_query("immune checkpoint"),
        &options,
        &endpoint(&server, "/works"),
    )
    .await;

    assert_eq!(result.status.state, SourceState::Empty);
    assert_eq!(result.status.attempts, 2, "5xx 应重试一次");
    assert_eq!(server.requests().len(), 2, "首次失败 + 1 次重试");
}

#[tokio::test]
async fn crossref_polite_pool_sets_mailto_and_user_agent() {
    let server = TestServer::start(vec![MockResponse::json(200, CROSSREF_EMPTY)]);
    let mut options = fast_options();
    options.email = "researcher@example.org".to_string();
    let _ = starchart_lib::search::crossref::search_at(
        &client(),
        &sample_query("test"),
        &options,
        &endpoint(&server, "/works"),
    )
    .await;

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let request_line = &requests[0].request_line;
    assert!(
        request_line.contains("mailto=researcher%40example.org")
            || request_line.contains("mailto=researcher@example.org"),
        "礼貌池应带 mailto 参数：{request_line}"
    );
    let headers = requests[0].headers.to_lowercase();
    assert!(
        headers.contains("user-agent: starchart/0.2 (mailto:researcher@example.org)"),
        "礼貌池 User-Agent 不对：{headers}"
    );
}

// ---------------------------------------------------------------------------
// arXiv
// ---------------------------------------------------------------------------

#[test]
fn arxiv_parses_entities_multiline_summary_and_ids() {
    let feed = parse_arxiv_feed(ARXIV_FEED).expect("arXiv Atom fixture 应可解析");
    assert_eq!(feed.total_results, Some(91611));
    assert_eq!(feed.entries.len(), 2);
    assert_eq!(feed.skipped_entries, 0);

    let first = &feed.entries[0];
    assert_eq!(first.arxiv_id, "2410.17110", "hit id 用去版本号的规范编号");
    assert_eq!(first.title, "Identities for the Rogers-Ramanujan Continued Fraction");
    assert_eq!(first.year, Some(2024), "年份取 published 的前 4 位");
    assert_eq!(first.url, "https://arxiv.org/abs/2410.17110v1");
    assert!(first.snippet.chars().count() <= 320);
    assert!(
        first.snippet.contains("&R(q)"),
        "summary 里的 &amp; 必须解码成 &：{}",
        first.snippet
    );
    assert!(
        !first.snippet.contains("&amp;") && !first.snippet.contains("&#"),
        "snippet 里不应残留实体：{}",
        first.snippet
    );
    assert!(
        first.snippet.ends_with('…'),
        "长 summary 应按 320 句界截断：{}",
        first.snippet
    );
    let authors = first.authors_short.as_deref().expect("应拼出作者短列表");
    assert!(authors.contains("Nayandeep Deka Baruah"));
    assert!(
        authors.contains("Pranjal Talukdar"),
        "两位作者应全列：{authors}"
    );

    let second = &feed.entries[1];
    assert_eq!(
        second.arxiv_id, "math/0505548",
        "老式 arXiv 编号要保留 math/ 前缀、去掉版本号"
    );
    assert_eq!(
        second.title, "On q-Euler numbers, q-Salie numbers and q-Carlitz numbers"
    );
    assert_eq!(second.doi.as_deref(), Some("10.4064/aa124-1-4"));
    assert!(
        !second.snippet.contains('\n'),
        "多段 summary 必须压成单行：{}",
        second.snippet
    );
    assert!(
        second.snippet.contains("q-Euler"),
        "多段 summary 正文不应丢失：{}",
        second.snippet
    );
    assert!(
        second.snippet.contains("n=0,1,2"),
        "多段/换行后的正文应保留成空格分隔：{}",
        second.snippet
    );

    for entry in &feed.entries {
        let (hit, sidecar) = arxiv_hit_from_item(entry, RETRIEVED_AT);
        assert_hit_shape(&hit, SourceId::Arxiv, "arxiv:");
        assert_eq!(sidecar.journal.as_deref(), Some("arXiv"));
        assert_eq!(hit.license, LicenseCode::Unknown, "arXiv 接口无 license");
        assert_sidecars_aligned(std::slice::from_ref(&hit), std::slice::from_ref(&sidecar));
    }
}

#[test]
fn arxiv_query_is_built_from_text() {
    assert_eq!(
        arxiv_build_query(&sample_query("  large language model  ")),
        "all:large language model"
    );
    assert_eq!(arxiv_build_query(&sample_query("   ")), "all:*");
}

#[tokio::test]
async fn arxiv_empty_feed_is_empty_state() {
    let server = TestServer::start(vec![MockResponse::xml(ARXIV_EMPTY)]);
    let options = fast_options();
    let result = starchart_lib::search::arxiv::search_at(
        &client(),
        &sample_query("PD-1 inhibitor resistance"),
        &options,
        &endpoint(&server, "/api/query"),
    )
    .await;

    assert_eq!(result.status.source, SourceId::Arxiv);
    assert_eq!(result.status.state, SourceState::Empty);
    assert_eq!(result.status.hits, 0);
    assert!(result.status.hits_known);
    assert_eq!(result.status.returned, 0);
    assert!(result.hits.is_empty());
    assert_eq!(
        result.effective_query, "all:PD-1 inhibitor resistance",
        "effective_query 应是实际发出的 search_query"
    );
}

#[tokio::test]
async fn arxiv_malformed_xml_is_schema_changed_not_empty() {
    let parsed = parse_arxiv_feed(ARXIV_MALFORMED);
    assert!(parsed.is_err(), "损坏 XML 必须报错，不能当 0 条");

    let server = TestServer::start(vec![MockResponse::xml(ARXIV_MALFORMED)]);
    let options = fast_options();
    let result = starchart_lib::search::arxiv::search_at(
        &client(),
        &sample_query("broken"),
        &options,
        &endpoint(&server, "/api/query"),
    )
    .await;

    assert_eq!(result.status.state, SourceState::SchemaChanged);
    assert_eq!(result.status.returned, 0);
    assert!(result.hits.is_empty());
    let note = result.status.note.as_deref().unwrap_or_default();
    assert!(note.contains("结构变化"), "应说明接口结构变化：{note}");
}

// ---------------------------------------------------------------------------
// Semantic Scholar
// ---------------------------------------------------------------------------

#[test]
fn semantic_scholar_parses_external_ids_and_fallback_snippet() {
    let page = parse_s2_response(S2_SEARCH).expect("S2 fixture 应可解析");
    assert_eq!(page.total, Some(2));
    assert_eq!(page.items.len(), 2);

    let first = parse_s2_item(&page.items[0]).expect("S2 记录应可解析");
    assert_eq!(
        first.paper_id,
        "c9b0f2e0e5a2f1b9a4c7d3e8f6a1b2c3d4e5f607"
    );
    assert_eq!(first.year, Some(2019));
    assert_eq!(
        first.doi.as_deref(),
        Some("10.1056/nejmoa1910231"),
        "externalIds.DOI 要归一化（小写）"
    );
    assert_eq!(
        first.pmid.as_deref(),
        Some("31562799"),
        "externalIds.PubMed 要归一化成纯数字"
    );
    assert_eq!(
        first.journal.as_deref(),
        Some("The New England Journal of Medicine")
    );
    assert_eq!(first.citation_count, Some(3542));
    assert_eq!(first.is_retracted, Some(false));
    assert_eq!(first.data_license, None, "openAccessPdf 为 null 时无数据许可");
    assert!(first.snippet.chars().count() <= 320);
    assert!(first.snippet.starts_with("BACKGROUND:"));
    assert!(first.snippet.ends_with('…'));

    let (hit, sidecar) = s2_hit_from_item(&first, RETRIEVED_AT);
    assert_eq!(hit.id, format!("semanticscholar:{}", first.paper_id));
    assert_eq!(
        hit.url,
        "https://www.semanticscholar.org/paper/c9b0f2e0e5a2f1b9a4c7d3e8f6a1b2c3d4e5f607"
    );
    assert_eq!(sidecar.doi.as_deref(), Some("10.1056/nejmoa1910231"));
    assert_eq!(sidecar.pmid.as_deref(), Some("31562799"));
    assert_eq!(sidecar.citation_count, Some(3542));
    assert_eq!(sidecar.is_retracted, Some(false));
    assert_hit_shape(&hit, SourceId::Semanticscholar, "semanticscholar:");
    assert_sidecars_aligned(std::slice::from_ref(&hit), std::slice::from_ref(&sidecar));

    let second = parse_s2_item(&page.items[1]).expect("S2 记录应可解析");
    assert_eq!(
        second.year,
        Some(2021),
        "year 缺失时回退 publicationDate"
    );
    assert!(
        second.snippet.contains("（S2 无摘要）"),
        "无摘要回退文案不对：{}",
        second.snippet
    );
    assert_eq!(second.is_retracted, Some(true));
    assert_eq!(second.data_license.as_deref(), Some("open-access"));
    let (second_hit, second_sidecar) = s2_hit_from_item(&second, RETRIEVED_AT);
    assert_eq!(second_sidecar.data_license.as_deref(), Some("open-access"));
    assert_hit_shape(&second_hit, SourceId::Semanticscholar, "semanticscholar:");
}

#[tokio::test]
async fn semantic_scholar_without_key_sends_no_x_api_key_header() {
    let server = TestServer::start(vec![MockResponse::json(200, S2_SEARCH)]);
    let options = fast_options();
    let result = starchart_lib::search::semanticscholar::search_at(
        &client(),
        &sample_query("immune checkpoint inhibitor"),
        &options,
        &endpoint(&server, "/graph/v1/paper/search"),
    )
    .await;

    assert_eq!(result.status.state, SourceState::Ok);
    assert_eq!(result.status.returned, 2);
    assert_sidecars_aligned(&result.hits, &result.sidecars);

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let headers = requests[0].headers.to_lowercase();
    assert!(
        !headers.contains("x-api-key"),
        "未配置 key 时不得带 x-api-key：{headers}"
    );
    assert!(
        requests[0].request_line.contains("fields=")
            && requests[0].request_line.contains("query="),
        "请求行应带 query/fields：{}",
        requests[0].request_line
    );
}

#[tokio::test]
async fn semantic_scholar_key_goes_only_into_header_never_url() {
    let server = TestServer::start(vec![MockResponse::json(200, S2_SEARCH)]);
    let mut options = fast_options();
    options.semanticscholar_key = Some("s2-secret-key-123456".to_string());
    let _ = starchart_lib::search::semanticscholar::search_at(
        &client(),
        &sample_query("test"),
        &options,
        &endpoint(&server, "/graph/v1/paper/search"),
    )
    .await;

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let headers = requests[0].headers.to_lowercase();
    assert!(
        headers.contains("x-api-key: s2-secret-key-123456"),
        "配置 key 后应通过 x-api-key 头发送：{headers}"
    );
    assert!(
        !requests[0].request_line.contains("s2-secret-key-123456"),
        "key 绝不能进 URL：{}",
        requests[0].request_line
    );
}

#[tokio::test]
async fn semantic_scholar_429_reports_retry_after_and_shared_pool_hint() {
    // 头里有 Retry-After：优先用头（真实 S2 429 响应体契约）。
    let server = TestServer::start(vec![MockResponse::json(429, S2_429)
        .with_header("Retry-After", "30")]);
    let options = fast_options();
    let result = starchart_lib::search::semanticscholar::search_at(
        &client(),
        &sample_query("immune checkpoint inhibitor"),
        &options,
        &endpoint(&server, "/graph/v1/paper/search"),
    )
    .await;

    assert_eq!(result.status.state, SourceState::RateLimited);
    assert_eq!(result.status.http_status, Some(429));
    assert_eq!(result.status.retry_after_sec, Some(30));
    assert!(result.hits.is_empty());
    let note = result.status.note.as_deref().unwrap_or_default();
    assert!(
        note.contains("共享池") && note.contains("S2_API_KEY"),
        "无 key 限流文案要提示共享池与配置 key：{note}"
    );

    // 头里没有时回退响应体 retryAfter（任务契约字段）。
    let body = r#"{"message":"Too Many Requests. Please wait and try again.","code":"429","retryAfter":45}"#;
    let server = TestServer::start(vec![MockResponse::json(429, body)]);
    let result = starchart_lib::search::semanticscholar::search_at(
        &client(),
        &sample_query("immune checkpoint inhibitor"),
        &options,
        &endpoint(&server, "/graph/v1/paper/search"),
    )
    .await;
    assert_eq!(result.status.state, SourceState::RateLimited);
    assert_eq!(result.status.retry_after_sec, Some(45));
}

#[test]
fn semantic_scholar_429_parser_prefers_header() {
    let parsed = parse_s2_429(S2_429, Some(12));
    assert_eq!(parsed.retry_after_sec, Some(12));
    assert_eq!(parsed.code.as_deref(), Some("429"));
    assert!(parsed.message.contains("Too Many Requests"));

    let body = r#"{"message":"slow down","retryAfter":"60"}"#;
    let parsed = parse_s2_429(body, None);
    assert_eq!(parsed.retry_after_sec, Some(60), "字符串形式也要能解析");
}

// ---------------------------------------------------------------------------
// DBLP
// ---------------------------------------------------------------------------

#[test]
fn dblp_parses_hits_and_keeps_missing_year_or_doi() {
    let page = parse_dblp_response(DBLP_SEARCH).expect("DBLP fixture 应可解析");
    assert_eq!(page.total, Some(3));
    assert_eq!(page.items.len(), 3);

    let first = parse_dblp_item(&page.items[0]).expect("DBLP 记录应可解析");
    assert_eq!(first.key, "conf/nips/HanPZ23");
    assert_eq!(first.year, Some(2023));
    assert_eq!(first.doi.as_deref(), Some("10.5555/3618408.3619000"));
    assert_eq!(first.journal.as_deref(), Some("NeurIPS"));
    assert_eq!(first.url, "https://doi.org/10.5555/3618408.3619000");
    let authors = first.authors_short.as_deref().expect("应拼出作者短列表");
    assert!(authors.contains("Jiawei Han"));
    assert!(authors.ends_with("et al."));
    assert!(
        first.snippet.contains("（DBLP 无摘要）"),
        "DBLP 无摘要回退不对：{}",
        first.snippet
    );

    let (hit, sidecar) = dblp_hit_from_item(&first, RETRIEVED_AT);
    assert_eq!(hit.id, "dblp:conf/nips/HanPZ23");
    assert_eq!(hit.url, first.url);
    assert_eq!(sidecar.doi.as_deref(), Some("10.5555/3618408.3619000"));
    assert_hit_shape(&hit, SourceId::Dblp, "dblp:");
    assert_sidecars_aligned(std::slice::from_ref(&hit), std::slice::from_ref(&sidecar));

    // ee 为数组时取第一个；单作者对象也要能解析。
    let second = parse_dblp_item(&page.items[1]).expect("DBLP 记录应可解析");
    assert_eq!(second.url, "https://example.org/mirror/jch-2022-001");
    assert_eq!(second.authors_short.as_deref(), Some("Ada Lovelace"));

    // 缺 year/doi 的条目不能丢；ee 缺失时 url 回退 dblp.org/rec/{key}。
    let third = parse_dblp_item(&page.items[2]).expect("缺 year/doi 也应保留");
    assert_eq!(third.year, None);
    assert_eq!(third.doi, None);
    assert_eq!(
        third.url, "https://dblp.org/rec/conf/xyz/NoYear",
        "ee 缺失时应回退 rec URL"
    );
}

#[tokio::test]
async fn dblp_empty_page_is_empty_state() {
    let server = TestServer::start(vec![MockResponse::json(200, DBLP_EMPTY)]);
    let options = fast_options();
    let result = starchart_lib::search::dblp::search_at(
        &client(),
        &sample_query("no such paper zzz"),
        &options,
        &endpoint(&server, "/search/publ/api"),
    )
    .await;

    assert_eq!(result.status.source, SourceId::Dblp);
    assert_eq!(result.status.state, SourceState::Empty);
    assert_eq!(result.status.hits, 0);
    assert!(result.status.hits_known);
    assert_eq!(result.status.returned, 0);
    assert!(result.hits.is_empty());

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].request_line.contains("format=json") && requests[0].request_line.contains("h=10"),
        "请求行应带 format/h 参数：{}",
        requests[0].request_line
    );
}

// ---------------------------------------------------------------------------
// 通用：四源 hit 8 字段 + sidecar 一一对应
// ---------------------------------------------------------------------------

#[test]
fn extended_sources_all_emit_valid_hits_and_aligned_sidecars() {
    let mut grouped: Vec<(SourceId, &str, Vec<SearchHit>, Vec<HitSidecar>)> = Vec::new();

    let crossref_page = parse_crossref_response(CROSSREF_ITEMS).expect("Crossref fixture");
    let mut hits = Vec::new();
    let mut sidecars = Vec::new();
    for value in &crossref_page.items {
        let item = parse_crossref_item(value).expect("Crossref 记录");
        let (hit, sidecar) = crossref_hit_from_item(&item, RETRIEVED_AT);
        hits.push(hit);
        sidecars.push(sidecar);
    }
    grouped.push((SourceId::Crossref, "crossref:", hits, sidecars));

    let arxiv_feed = parse_arxiv_feed(ARXIV_FEED).expect("arXiv fixture");
    let mut hits = Vec::new();
    let mut sidecars = Vec::new();
    for item in &arxiv_feed.entries {
        let (hit, sidecar) = arxiv_hit_from_item(item, RETRIEVED_AT);
        hits.push(hit);
        sidecars.push(sidecar);
    }
    grouped.push((SourceId::Arxiv, "arxiv:", hits, sidecars));

    let s2_page = parse_s2_response(S2_SEARCH).expect("S2 fixture");
    let mut hits = Vec::new();
    let mut sidecars = Vec::new();
    for value in &s2_page.items {
        let item = parse_s2_item(value).expect("S2 记录");
        let (hit, sidecar) = s2_hit_from_item(&item, RETRIEVED_AT);
        hits.push(hit);
        sidecars.push(sidecar);
    }
    grouped.push((SourceId::Semanticscholar, "semanticscholar:", hits, sidecars));

    let dblp_page = parse_dblp_response(DBLP_SEARCH).expect("DBLP fixture");
    let mut hits = Vec::new();
    let mut sidecars = Vec::new();
    for value in &dblp_page.items {
        let item = parse_dblp_item(value).expect("DBLP 记录");
        let (hit, sidecar) = dblp_hit_from_item(&item, RETRIEVED_AT);
        hits.push(hit);
        sidecars.push(sidecar);
    }
    grouped.push((SourceId::Dblp, "dblp:", hits, sidecars));

    let mut total = 0usize;
    for (source, prefix, hits, sidecars) in grouped {
        assert!(!hits.is_empty(), "{source:?} fixture 应至少产出 1 条 hit");
        total += hits.len();
        assert_sidecars_aligned(&hits, &sidecars);
        for hit in &hits {
            assert_hit_shape(hit, source, prefix);
        }
    }
    assert_eq!(total, 9, "四源 fixture 合计 9 条");
}
