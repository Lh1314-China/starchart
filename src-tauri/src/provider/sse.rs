//! SSE（Server-Sent Events）解析。
//!
//! 厂商的流式响应都是 SSE，但细节不完全一致（有的用 `event:` 字段，有的只发
//! `data:`；`[DONE]` 只有 OpenAI 系发）。这里只做协议层解析，事件语义交给上层。

/// 一个完整的 SSE 事件。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// 增量 SSE 解析器：喂字节，吐出完整事件。
///
/// 按行缓冲原始字节直到换行，因此多字节 UTF-8 字符被 chunk 切开也不会乱码。
#[derive(Debug, Default)]
pub struct SseParser {
    buffer: Vec<u8>,
    event: Option<String>,
    data_lines: Vec<String>,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂入一个网络 chunk，返回其中已经完整的事件。
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();

        while let Some(newline) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let mut line_bytes: Vec<u8> = self.buffer.drain(..=newline).collect();
            line_bytes.pop(); // 去掉 '\n'
            if line_bytes.last() == Some(&b'\r') {
                line_bytes.pop();
            }
            let line = String::from_utf8_lossy(&line_bytes).into_owned();
            self.process_line(&line, &mut events);
        }

        events
    }

    /// 流结束时调用：把没有以空行结尾的残余事件也吐出来。
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut events = Vec::new();
        if !self.buffer.is_empty() {
            let line = String::from_utf8_lossy(&self.buffer).into_owned();
            self.buffer.clear();
            self.process_line(&line, &mut events);
        }
        self.dispatch(&mut events);
        events
    }

    fn process_line(&mut self, line: &str, events: &mut Vec<SseEvent>) {
        if line.is_empty() {
            self.dispatch(events);
            return;
        }
        if line.starts_with(':') {
            // 注释 / keep-alive
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => self.data_lines.push(value.to_string()),
            // id / retry / 未知字段按规范忽略
            _ => {}
        }
    }

    fn dispatch(&mut self, events: &mut Vec<SseEvent>) {
        if self.data_lines.is_empty() && self.event.is_none() {
            return;
        }
        let data = self.data_lines.join("\n");
        events.push(SseEvent {
            event: self.event.take(),
            data,
        });
        self.data_lines.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(chunks: &[&str]) -> Vec<SseEvent> {
        let mut parser = SseParser::new();
        let mut events = Vec::new();
        for chunk in chunks {
            events.extend(parser.push(chunk.as_bytes()));
        }
        events.extend(parser.finish());
        events
    }

    #[test]
    fn parses_simple_event() {
        let events = collect(&["data: {\"a\":1}\n\n"]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "{\"a\":1}");
        assert_eq!(events[0].event, None);
    }

    #[test]
    fn parses_event_field_and_crlf() {
        let events = collect(&["event: delta\r\ndata: hello\r\n\r\n"]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event.as_deref(), Some("delta"));
        assert_eq!(events[0].data, "hello");
    }

    #[test]
    fn joins_multi_line_data() {
        let events = collect(&["data: line1\ndata: line2\n\n"]);
        assert_eq!(events[0].data, "line1\nline2");
    }

    #[test]
    fn ignores_comments_and_keepalive() {
        let events = collect(&[": ping\n\n", "data: ok\n\n"]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "ok");
    }

    #[test]
    fn handles_split_chunks_and_multibyte() {
        // "你" 的 UTF-8 是 e4 bd a0，故意在中间切开
        let mut parser = SseParser::new();
        let mut events = Vec::new();
        events.extend(parser.push(b"data: \xe4\xbd"));
        events.extend(parser.push(b"\xa0\xe4\xbd\xa0\n\n"));
        events.extend(parser.finish());
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "你你");
    }

    #[test]
    fn handles_done_marker() {
        let events = collect(&["data: [DONE]\n\n"]);
        assert_eq!(events[0].data, "[DONE]");
    }

    #[test]
    fn flushes_trailing_event_without_blank_line() {
        let events = collect(&["data: tail"]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "tail");
    }
}
