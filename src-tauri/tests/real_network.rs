//! 真实联网冒烟（手动执行，不纳入默认测试）：
//! `cargo test --test real_network -- --ignored --nocapture`
//!
//! 目的：验证接入层 v3 的四个免费源（Crossref / arXiv / Semantic Scholar / DBLP）
//! 在本机能真实返回，并打印每源状态与取回条数。默认 `cargo test` 不会跑它。

use std::time::Duration;

use starchart_lib::search::types::{SearchOptions, SearchQuery, SourceId, SourceState};
use starchart_lib::search::SearchService;

fn options(sources: Vec<SourceId>) -> SearchOptions {
    SearchOptions {
        per_source_timeout: Duration::from_secs(30),
        total_budget: Duration::from_secs(60),
        max_retries: 1,
        limit_per_source: 5,
        tool: "starchart".to_string(),
        email: "starchart@example.com".to_string(),
        openalex_key: None,
        semanticscholar_key: None,
        selected_sources: sources,
    }
}

#[tokio::test]
#[ignore = "真实联网冒烟，手动运行"]
async fn extended_sources_real_network_smoke() {
    let client = starchart_lib::net::build_client().expect("http client");
    let service = SearchService::new(client);
    let query = SearchQuery {
        text: "PD-1 inhibitor resistance non-small cell lung cancer".to_string(),
        expanded: Vec::new(),
        date_from: None,
        date_to: None,
        limit_per_source: Some(5),
    };
    let outcome = service
        .search(query, options(SourceId::extended().to_vec()))
        .await;

    println!("\n=== 接入层 v3 真实联网结果 ===");
    for status in &outcome.coverage {
        println!(
            "[{}] state={:?} hits={} returned={} elapsed={}ms note={:?}",
            status.source.label(),
            status.state,
            status.hits,
            status.returned,
            status.elapsed_ms,
            status.note
        );
    }
    println!(
        "raw={} cluster={} hits={}",
        outcome.raw_count,
        outcome.cluster_count,
        outcome.hits.len()
    );
    for hit in outcome.hits.iter().take(5) {
        println!("- [{}] {} ({:?}) {}", hit.source.as_str(), hit.title, hit.year, hit.license.as_str());
    }

    let ok_sources = outcome
        .coverage
        .iter()
        .filter(|status| {
            matches!(
                status.state,
                SourceState::Ok | SourceState::Empty | SourceState::Partial
            )
        })
        .count();
    assert!(
        ok_sources >= 2,
        "四源真实联网至少应有 2 个源连通（实际 {ok_sources}）：{:?}",
        outcome
            .coverage
            .iter()
            .map(|status| (status.source.label(), status.state))
            .collect::<Vec<_>>()
    );
}

/// PubMed 宽松模式真实联网验证：7 概念全 AND 命中 0 时，自动去掉低权重概念重查。
#[tokio::test]
#[ignore = "真实联网冒烟，手动运行"]
async fn pubmed_loose_mode_real_network() {
    let client = starchart_lib::net::build_client().expect("http client");
    let service = SearchService::new(client);
    let query = SearchQuery {
        text: "hepatocyte-secreted bispecific T cell engager liver in vivo CAR-T".to_string(),
        expanded: Vec::new(),
        date_from: None,
        date_to: None,
        limit_per_source: Some(5),
    };
    let mut opts = options(vec![SourceId::Pubmed]);
    opts.per_source_timeout = Duration::from_secs(30);
    let outcome = service.search(query, opts).await;
    let status = &outcome.coverage[0];
    println!(
        "[PubMed] state={:?} mode={} hits={} returned={} note={:?}",
        status.state, status.mode, status.hits, status.returned, status.note
    );
    assert_eq!(status.mode, "loose", "首轮 0 条应进入宽松模式");
    assert!(status.hits > 0, "放宽后应命中真实文献（不能伪造 0）");
    let note = status.note.as_deref().unwrap_or_default();
    assert!(note.contains("宽松模式"), "note 必须写清宽松模式：{note}");
    assert!(note.contains("放宽 query="), "note 必须写清放宽后的 query：{note}");
    assert!(note.contains("hepatocyte secreted"), "query 应为放宽后的核心词：{note}");
    assert!(!outcome.hits.is_empty(), "应有真实命中返回");
}
