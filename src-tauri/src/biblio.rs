//! 文献导入：RIS / BibTeX → 统一的 `ImportCandidate`。
//!
//! 解析使用轮子 `biblib`（MIT OR Apache-2.0，0.8.x），只开 `ris` + `bib` 两个 feature，
//! 不启用其 dedupe/rayon 引擎；导入去重交给 B2 的「同项目同 DOI 唯一」索引与批内归一化去重。
//!
//! 红线：内容只在本机解析；不做网络请求；不写日志中的文献正文。

use crate::error::AppError;

/// 单条导入候选（已归一化，等待仓储层去重入库）。
#[derive(Debug, Clone)]
pub struct ImportCandidate {
    pub title: String,
    pub authors_json: String,
    pub journal: Option<String>,
    pub year: Option<i64>,
    pub doi: Option<String>,
    pub pmid: Option<String>,
    pub pmcid: Option<String>,
    pub url: Option<String>,
    pub abstract_text: Option<String>,
    pub source_type: String,
    pub raw_meta: String,
}

/// 解析结果：格式 + 候选 + 无标题被跳过的条数 + 实际解码编码。
#[derive(Debug, Clone)]
pub struct ParsedImport {
    pub format: &'static str,
    pub encoding: &'static str,
    pub candidates: Vec<ImportCandidate>,
    pub skipped_no_title: usize,
}

/// 导入文件大小上限（5 MB），防止误传超大文件卡死 UI。
pub const MAX_IMPORT_BYTES: usize = 5 * 1024 * 1024;

/// 字节解码：先试 UTF-8；失败再用 GBK（encoding_rs，兼容多数中文文献导出）。
///
/// 返回 (文本, 编码标签)。GBK 解码有非法字节时退回 UTF-8 lossy，
/// 标签写 `utf-8(lossy)`，不静默丢信息。
pub fn decode_bytes(bytes: &[u8]) -> (String, &'static str) {
    let bytes = strip_bom(bytes);
    if let Ok(text) = std::str::from_utf8(bytes) {
        return (text.to_string(), "utf-8");
    }
    let (decoded, _encoding_used, had_errors) = encoding_rs::GBK.decode(bytes);
    if had_errors {
        (String::from_utf8_lossy(bytes).to_string(), "utf-8(lossy)")
    } else {
        (decoded.into_owned(), "gbk")
    }
}

/// 去掉 UTF-8/UTF-16 BOM（excel/windows 导出偶尔带）。
fn strip_bom(bytes: &[u8]) -> &[u8] {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        &bytes[3..]
    } else {
        bytes
    }
}

/// 解析 RIS / BibTeX 文本（调用方保证已是 UTF-8 字符串）。
pub fn parse_bibliography(content: &str) -> Result<ParsedImport, AppError> {
    parse_text(content, "utf-8")
}

/// 从原始字节解析：先做编码探测（UTF-8 → GBK），再走 RIS/BibTeX 解析。
pub fn parse_bibliography_bytes(bytes: &[u8]) -> Result<ParsedImport, AppError> {
    let (text, encoding) = decode_bytes(bytes);
    parse_text(&text, encoding)
}

fn parse_text(content: &str, encoding: &'static str) -> Result<ParsedImport, AppError> {
    if content.trim().is_empty() {
        return Err(AppError::invalid_request("导入内容为空")
            .with_hint("支持 RIS（.ris）与 BibTeX（.bib）"));
    }
    if content.len() > MAX_IMPORT_BYTES {
        return Err(AppError::invalid_request("导入文件过大（上限 5 MB）"));
    }

    let trimmed = content.trim_start();
    let (format, citations) = if trimmed.starts_with('@') {
        use biblib::{BibParser, CitationParser};
        let parsed = BibParser::new().parse(content).map_err(|error| {
            AppError::invalid_request("BibTeX 解析失败")
                .with_hint("请检查 .bib 文件是否完整（大括号/逗号是否配对）")
                .with_detail(format!("{}（第 {:?} 行）", error.error, error.line))
        })?;
        ("bibtex", parsed)
    } else {
        use biblib::{CitationParser, RisParser};
        let parsed = RisParser::new().parse(content).map_err(|error| {
            AppError::invalid_request("RIS 解析失败")
                .with_hint("请检查 .ris 文件是否完整（每条以 TY  - 开头、ER  - 结尾）")
                .with_detail(format!("{}（第 {:?} 行）", error.error, error.line))
        })?;
        ("ris", parsed)
    };
    if citations.is_empty() {
        return Err(AppError::invalid_request(format!(
            "没有从 {format} 内容中解析到任何文献"
        ))
        .with_hint("确认文件是 RIS（TY  - … ER  -）或 BibTeX（@article{…}）"));
    }

    let mut candidates = Vec::with_capacity(citations.len());
    let mut skipped_no_title = 0usize;
    for citation in citations {
        let title = citation.title.trim().to_string();
        if title.is_empty() {
            skipped_no_title += 1;
            continue;
        }
        let authors_short = format_authors(&citation.authors);
        let authors_json = serde_json::json!([{
            "authorsShort": if authors_short.is_empty() { serde_json::Value::Null } else { serde_json::Value::String(authors_short) },
            "journal": citation.journal,
        }])
        .to_string();
        let year = citation.date.as_ref().map(|date| date.year as i64);
        let doi = citation.doi.as_deref().and_then(normalize_doi);
        let source_type = if is_preprint(&citation.citation_type) {
            "preprint"
        } else {
            "paper"
        };
        let raw_meta = serde_json::json!({
            "import": true,
            "format": format,
            "citationType": citation.citation_type,
            "keywords": citation.keywords,
            "volume": citation.volume,
            "issue": citation.issue,
            "pages": citation.pages,
            "publisher": citation.publisher,
        })
        .to_string();
        candidates.push(ImportCandidate {
            title,
            authors_json,
            journal: citation.journal,
            year,
            doi,
            pmid: citation.pmid.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string),
            pmcid: citation.pmc_id.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string),
            url: citation
                .urls
                .iter()
                .map(|value| value.trim())
                .find(|value| !value.is_empty())
                .map(str::to_string),
            abstract_text: citation
                .abstract_text
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            source_type: source_type.to_string(),
            raw_meta,
        });
    }

    Ok(ParsedImport {
        format,
        encoding,
        candidates,
        skipped_no_title,
    })
}

fn format_authors(authors: &[biblib::Author]) -> String {
    let mut names: Vec<String> = authors
        .iter()
        .filter_map(|author| {
            let family = author.name.trim();
            if family.is_empty() {
                return None;
            }
            match author.given_name.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                Some(given) => Some(format!("{family} {given}")),
                None => Some(family.to_string()),
            }
        })
        .collect();
    if names.len() > 6 {
        names.truncate(6);
        names.push("et al.".to_string());
    }
    names.join(", ")
}

fn is_preprint(citation_type: &[String]) -> bool {
    citation_type.iter().any(|value| {
        let lower = value.to_lowercase();
        lower.contains("preprint") || lower.contains("arxiv") || lower.contains("biorxiv")
    })
}

/// DOI 归一化：去前缀、去尾部标点、统一小写（与 B2 唯一索引的存法一致）。
pub fn normalize_doi(raw: &str) -> Option<String> {
    let mut value = raw.trim().to_string();
    for prefix in ["https://doi.org/", "http://doi.org/", "https://dx.doi.org/", "doi:"] {
        if let Some(stripped) = value.to_lowercase().strip_prefix(prefix) {
            value = stripped.to_string();
            break;
        }
    }
    let value = value
        .trim()
        .trim_end_matches(['.', ',', ';', ')', ']', '}'])
        .to_lowercase();
    if value.is_empty() || value.contains(char::is_whitespace) {
        None
    } else {
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RIS_SAMPLE: &str = "TY  - JOUR
TI  - Machine Learning in Healthcare
AU  - Smith, John
AU  - Doe, Jane
PY  - 2023
JO  - Journal of Medical AI
DO  - 10.1000/EXAMPLE.1
AB  - A short abstract.
UR  - https://example.org/paper-1
ER  -

TY  - JOUR
TI  - A Second Paper
AU  - Wang, Wei
PY  - 2024
DO  - https://doi.org/10.1000/second
ER  -
";

    const BIB_SAMPLE: &str = "@article{smith2024,
  title = {Machine Learning in Healthcare},
  author = {Smith, John and Doe, Jane},
  journal = {Journal of Medical AI},
  date = {2024-05-02},
  doi = {10.1000/BIB.1},
  url = {https://example.org/bib-1},
  abstract = {Bib abstract.}
}
";

    #[test]
    fn parses_ris_and_normalizes_fields() {
        let parsed = parse_bibliography(RIS_SAMPLE).expect("RIS 应解析成功");
        assert_eq!(parsed.format, "ris");
        assert_eq!(parsed.candidates.len(), 2);
        let first = &parsed.candidates[0];
        assert_eq!(first.title, "Machine Learning in Healthcare");
        assert_eq!(first.year, Some(2023));
        assert_eq!(first.doi.as_deref(), Some("10.1000/example.1"));
        assert_eq!(first.journal.as_deref(), Some("Journal of Medical AI"));
        assert_eq!(first.source_type, "paper");
        assert!(first.authors_json.contains("Smith"));
        assert_eq!(parsed.candidates[1].doi.as_deref(), Some("10.1000/second"));
    }

    #[test]
    fn parses_bibtex() {
        let parsed = parse_bibliography(BIB_SAMPLE).expect("BibTeX 应解析成功");
        assert_eq!(parsed.format, "bibtex");
        assert_eq!(parsed.candidates.len(), 1);
        let only = &parsed.candidates[0];
        assert_eq!(only.title, "Machine Learning in Healthcare");
        assert_eq!(only.doi.as_deref(), Some("10.1000/bib.1"));
        assert_eq!(only.year, Some(2024));
        assert_eq!(only.abstract_text.as_deref(), Some("Bib abstract."));
    }

    #[test]
    fn rejects_empty_and_garbage() {
        assert!(parse_bibliography("   ").is_err());
        assert!(parse_bibliography("这不是文献格式").is_err());
        let too_big = "x".repeat(MAX_IMPORT_BYTES + 1);
        assert!(parse_bibliography(&too_big).is_err());
    }

    #[test]
    fn parses_sample_ris_fixture() {
        let content = include_str!("../tests/fixtures/import/sample.ris");
        let parsed = parse_bibliography(content).expect("样例 RIS 应解析成功");
        assert_eq!(parsed.format, "ris");
        assert_eq!(parsed.candidates.len(), 3);
        assert_eq!(parsed.candidates[0].doi.as_deref(), Some("10.1000/starchart.ris.001"));
        assert_eq!(parsed.candidates[2].doi, None);
        assert!(parsed.candidates[0].title.contains("Immune checkpoint"));
    }

    #[test]
    fn decodes_gbk_ris_fixture() {
        let bytes = include_bytes!("../tests/fixtures/import/sample_gbk.ris");
        let (text, encoding) = decode_bytes(bytes);
        assert_eq!(encoding, "gbk", "GBK 字节应被识别为 gbk");
        assert!(text.contains("肝细胞分泌"));
        let parsed = parse_bibliography_bytes(bytes).expect("GBK RIS 应解析成功");
        assert_eq!(parsed.format, "ris");
        assert_eq!(parsed.encoding, "gbk");
        assert_eq!(parsed.candidates.len(), 1);
        assert_eq!(
            parsed.candidates[0].title,
            "肝细胞分泌的双特异性 T 细胞衔接器研究"
        );
    }

    #[test]
    fn decodes_utf8_and_strips_bom() {
        let (text, encoding) = decode_bytes("TY  - JOUR\nTI  - 中文标题\nER  -\n".as_bytes());
        assert_eq!(encoding, "utf-8");
        assert!(text.contains("中文标题"));
        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(b"TY  - JOUR\nTI  - Bom Title\nER  -\n");
        let (text, encoding) = decode_bytes(&with_bom);
        assert_eq!(encoding, "utf-8");
        assert!(text.starts_with("TY  - JOUR"));
    }

    #[test]
    fn normalizes_dois() {
        assert_eq!(normalize_doi("https://doi.org/10.1000/ABC.2"), Some("10.1000/abc.2".to_string()));
        assert_eq!(normalize_doi("doi: 10.1000/X"), Some("10.1000/x".to_string()));
        assert_eq!(normalize_doi("  "), None);
    }
}
