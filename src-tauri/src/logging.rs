use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use log::{LevelFilter, Log, Metadata, Record};
use regex::Regex;

use crate::error::AppError;

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
static REDACTORS: OnceLock<Vec<Regex>> = OnceLock::new();

/// 日志脱敏器：任何写进日志的文本都先过这里。
///
/// 覆盖：
/// - `Authorization: Bearer xxx`
/// - `sk-...` 形式的厂商 key
/// - `api_key=xxx` / `x-api-key: xxx` / `secret=xxx`
/// - 40 位以上的十六进制串（多数 token 的形态）
pub fn redact(input: &str) -> String {
    let redactors = REDACTORS.get_or_init(|| {
        vec![
            Regex::new(r"(?i)\bbearer\s+[A-Za-z0-9\-._~+/]{4,}=*").expect("bearer 正则"),
            Regex::new(r"\bsk-[A-Za-z0-9_\-]{4,}").expect("sk 正则"),
            Regex::new(
                r#"(?i)\b(?:api[-_]?key|x-api-key|access[-_]?token|secret|authorization)["']?\s*[:=]\s*["']?[A-Za-z0-9\-._~+/]{4,}["']?"#,
            )
            .expect("key 正则"),
            Regex::new(r"\b[A-Fa-f0-9]{40,}\b").expect("长十六进制正则"),
        ]
    });

    let mut output = input.to_string();
    for regex in redactors {
        output = regex.replace_all(&output, "***").into_owned();
    }
    output
}

fn timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string()
}

struct FileLogger {
    file: Mutex<Option<File>>,
    level: LevelFilter,
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= self.level
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!(
            "[{}] [{}] [{}] {}\n",
            timestamp(),
            record.level(),
            record.target(),
            record.args()
        );
        let line = redact(&line);

        if let Ok(mut guard) = self.file.lock() {
            if let Some(file) = guard.as_mut() {
                let _ = file.write_all(line.as_bytes());
                let _ = file.flush();
            }
        }
        // 同时打到 stderr，`pnpm tauri dev` 的终端里能直接看到。
        eprint!("{line}");
    }

    fn flush(&self) {}
}

/// 初始化日志：写文件 + stderr。返回日志文件路径。
pub fn init(log_dir: &Path) -> Result<PathBuf, AppError> {
    std::fs::create_dir_all(log_dir)?;
    let path = log_dir.join("starchart.log");
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| AppError::internal("无法打开日志文件").with_detail(e.to_string()))?;

    let _ = LOG_PATH.set(path.clone());
    let logger = FileLogger {
        file: Mutex::new(Some(file)),
        level: LevelFilter::Debug,
    };
    log::set_boxed_logger(Box::new(logger))
        .map_err(|e| AppError::internal("日志器初始化失败").with_detail(e.to_string()))?;
    log::set_max_level(LevelFilter::Debug);
    Ok(path)
}

pub fn log_path() -> Option<&'static PathBuf> {
    LOG_PATH.get()
}

/// 读取日志文件最后 N 行（给设置页的「查看日志」用）。
pub fn tail(lines: usize) -> Result<String, AppError> {
    let Some(path) = LOG_PATH.get() else {
        return Ok(String::new());
    };
    let content = std::fs::read_to_string(path)
        .map_err(|e| AppError::internal("读取日志失败").with_detail(e.to_string()))?;
    let collected: Vec<&str> = content.lines().collect();
    let start = collected.len().saturating_sub(lines);
    Ok(collected[start..].join("\n"))
}

#[cfg(test)]
mod tests {
    use super::redact;

    #[test]
    fn redacts_bearer_token() {
        let text = "请求头 Authorization: Bearer sk-abcdef1234567890 已发送";
        let out = redact(text);
        assert!(!out.contains("abcdef1234567890"), "明文 key 泄露: {out}");
        assert!(out.contains("***"));
    }

    #[test]
    fn redacts_sk_key() {
        let out = redact("当前 key = sk-proj-AAAAAAAA1111");
        assert!(!out.contains("AAAAAAAA1111"), "明文 key 泄露: {out}");
    }

    #[test]
    fn redacts_api_key_assignment() {
        let out = redact(r#"{"api_key":"abcdefgh12345678","model":"deepseek-chat"}"#);
        assert!(!out.contains("abcdefgh12345678"), "明文 key 泄露: {out}");
        assert!(out.contains("deepseek-chat"), "正常字段不应被误删: {out}");
    }

    #[test]
    fn keeps_normal_text() {
        let text = "provider=deepseek model=deepseek-chat 首 token 320ms";
        assert_eq!(redact(text), text);
    }
}
