use std::collections::VecDeque;

pub const MAX_BREADCRUMBS: usize = 50;

pub const SESSION_MAP_CAPACITY_BYTES: usize = 16 * 1024;

pub const MAX_CRASH_LOG_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct BreadcrumbRing {
    session_header: String,
    entries: VecDeque<String>,
}

impl BreadcrumbRing {
    pub fn new(session_start: &str, pid: u32, version: &str) -> Self {
        let session_header =
            format!("SessionStart: {session_start} | PID: {pid} | Version: {version}\r\n");
        Self {
            session_header,
            entries: VecDeque::with_capacity(MAX_BREADCRUMBS),
        }
    }

    pub fn push(&mut self, time_hms_ms: &str, tid: u32, module: &str, action: &str) {
        if self.entries.len() >= MAX_BREADCRUMBS {
            self.entries.pop_front();
        }
        let line = format!("[{time_hms_ms}] [T{tid}] [{module}] {action}");
        self.entries.push_back(line);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn snapshot(&self) -> String {
        let mut out = String::new();
        for item in &self.entries {
            out.push_str(item);
            out.push_str("\r\n");
        }
        out
    }

    pub fn format_session_payload(&self, last_active: &str) -> String {
        let mut text = String::with_capacity(2048);
        text.push_str(&self.session_header);
        text.push_str("LastActive: ");
        text.push_str(last_active);
        text.push_str("\r\n--- 最近操作轨迹 ---\r\n");
        for item in &self.entries {
            text.push_str(item);
            text.push_str("\r\n");
        }
        let max_payload = SESSION_MAP_CAPACITY_BYTES - 1;
        if text.len() > max_payload {
            let end = truncate_utf8_bytes(&text, max_payload).len();
            text.truncate(end);
        }
        text
    }
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

pub fn parse_session_diag_bytes(raw: &[u8]) -> Option<String> {
    let valid_len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    if valid_len == 0 {
        return None;
    }
    let text = String::from_utf8_lossy(&raw[..valid_len]);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn format_abnormal_exit_report(detect_time: &str, previous_session: &str) -> String {
    format!(
        "==================== 检测到上次会话非正常退出 / 闪退 ====================\r\n\
         检测时间: {detect_time}\r\n\
         --- 上次会话残留状态与最后操作轨迹 ---\r\n\
         {previous_session}\r\n\
         ========================================================================\r\n"
    )
}

pub fn format_panic_report(
    time: &str,
    tid: u32,
    location: &str,
    message: &str,
    breadcrumbs_snapshot: &str,
) -> String {
    let trace_body = if breadcrumbs_snapshot.trim().is_empty() {
        "(无记录)\r\n"
    } else {
        breadcrumbs_snapshot
    };
    format!(
        "==================== 未处理/关键异常 (Panic) ====================\r\n\
         时间: {time}\r\n\
         线程: TID={tid}\r\n\
         位置: {location}\r\n\
         异常: {message}\r\n\
         --- 异常前最近操作轨迹 (最多 50 条) ---\r\n\
         {trace_body}\
         ========================================================================\r\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_evicts_oldest_beyond_50_entries() {
        let mut ring = BreadcrumbRing::new("2026-11-27 10:00:00.000", 1234, "3.0.0");
        for i in 1..=65 {
            ring.push("10:00:01.000", 1, "App", &format!("step-{i}"));
        }

        assert_eq!(ring.len(), MAX_BREADCRUMBS);
        let snap = ring.snapshot();
        assert!(!snap.contains("step-15\r\n"));
        assert!(snap.contains("step-16\r\n"));
        assert!(snap.contains("step-65\r\n"));
    }

    #[test]
    fn session_buffer_caps_at_16383_bytes_with_nul_terminator_and_valid_utf8() {
        let mut ring = BreadcrumbRing::new("2026-11-27 10:00:00.000", 42, "3.0.0");
        let long_action = "中文操作轨迹测试数据".repeat(40);
        for i in 0..MAX_BREADCRUMBS {
            ring.push("10:00:01.123", 7, "Todo", &format!("{i}:{long_action}"));
        }

        let payload = ring.format_session_payload("2026-11-27 10:01:00.000");
        assert!(payload.len() < SESSION_MAP_CAPACITY_BYTES);
        assert!(payload.len() > 16000, "有效内容应尽量填满 16KB 缓冲");

        let mut buf = [0xFFu8; SESSION_MAP_CAPACITY_BYTES];
        buf[..payload.len()].copy_from_slice(payload.as_bytes());
        buf[payload.len()] = 0;

        let parsed = parse_session_diag_bytes(&buf).expect("截断后必须保持合法 UTF-8 并按 NUL 终止");
        assert!(parsed.starts_with("SessionStart: 2026-11-27 10:00:00.000 | PID: 42 | Version: 3.0.0\r\n"));
        assert!(parsed.contains("LastActive: 2026-11-27 10:01:00.000\r\n"));
    }
}
