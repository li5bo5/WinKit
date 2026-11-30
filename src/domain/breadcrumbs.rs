use std::collections::VecDeque;

/// 环形轨迹队列最大保留条数（对齐 C# `DiagnosticLogger.MaxBreadcrumbs`）。
pub const MAX_BREADCRUMBS: usize = 50;

/// `.session.diag` 固定内存映射容量（16 KB，对齐 C# `SessionMapCapacityBytes`）。
pub const SESSION_MAP_CAPACITY_BYTES: usize = 16 * 1024;

/// `crash.log` 单文件轮转阈值（5 MB，对齐 C# `MaxCrashLogBytes`）。
pub const MAX_CRASH_LOG_BYTES: u64 = 5 * 1024 * 1024;

/// 50 条脱敏操作轨迹环形缓冲区与 `.session.diag` 16 KB 序列化纯逻辑（零磁盘 IO 依赖）。
#[derive(Debug, Clone)]
pub struct BreadcrumbRing {
    session_header: String,
    entries: VecDeque<String>,
}

impl BreadcrumbRing {
    /// 创建新会话轨迹缓冲。
    ///
    /// `session_start` 格式为 `yyyy-MM-dd HH:mm:ss.fff`。
    pub fn new(session_start: &str, pid: u32, version: &str) -> Self {
        let session_header =
            format!("SessionStart: {session_start} | PID: {pid} | Version: {version}\r\n");
        Self {
            session_header,
            entries: VecDeque::with_capacity(MAX_BREADCRUMBS),
        }
    }

    /// 追加一条脱敏操作轨迹；超出 50 条时淘汰最早记录。
    ///
    /// `time_hms_ms` 格式为 `HH:mm:ss.fff`。
    pub fn push(&mut self, time_hms_ms: &str, tid: u32, module: &str, action: &str) {
        if self.entries.len() >= MAX_BREADCRUMBS {
            self.entries.pop_front();
        }
        let line = format!("[{time_hms_ms}] [T{tid}] [{module}] {action}");
        self.entries.push_back(line);
    }

    /// 当前队列中的轨迹条数（仅单测断言使用）。
    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    /// 输出全部轨迹的多行快照文本（每行以 `\r\n` 结尾）。
    pub fn snapshot(&self) -> String {
        let mut out = String::new();
        for item in &self.entries {
            out.push_str(item);
            out.push_str("\r\n");
        }
        out
    }

    /// 将当前会话头与轨迹序列化至固定 16 KB（`16384` 字节）缓冲区。
    ///
    /// 契约：正文 UTF-8 字节长度严格不超过 `16383` 字节（按 UTF-8 字符边界安全截断），
    /// 紧随正文末尾写入 `0x00` 终止符，且缓冲区最后一个字节始终为 `0x00`。
    pub fn serialize_session_buffer(&self, last_active: &str) -> [u8; SESSION_MAP_CAPACITY_BYTES] {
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
        let truncated = truncate_utf8_bytes(&text, max_payload);

        let mut buf = [0u8; SESSION_MAP_CAPACITY_BYTES];
        let payload = truncated.as_bytes();
        buf[..payload.len()].copy_from_slice(payload);
        buf[payload.len()] = 0;
        buf
    }
}

/// 按 UTF-8 字符边界安全截断，保证返回切片字节数不超过 `max_bytes`。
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

/// 从 `.session.diag` 原始字节流中解析有效 UTF-8 会话内容（遇到首个 `0x00` 终止）。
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

/// 构造异常退出残留恢复报告正文。
pub fn format_abnormal_exit_report(detect_time: &str, previous_session: &str) -> String {
    format!(
        "==================== 检测到上次会话非正常退出 / 闪退 ====================\r\n\
         检测时间: {detect_time}\r\n\
         --- 上次会话残留状态与最后操作轨迹 ---\r\n\
         {previous_session}\r\n\
         ========================================================================\r\n"
    )
}

/// 构造 Panic 崩溃报告正文。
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

        let buf = ring.serialize_session_buffer("2026-11-27 10:01:00.000");
        assert_eq!(buf.len(), SESSION_MAP_CAPACITY_BYTES);
        assert_eq!(buf[SESSION_MAP_CAPACITY_BYTES - 1], 0);

        let nul_pos = buf
            .iter()
            .position(|&b| b == 0)
            .expect("必须存在 0x00 终止符");
        assert!(nul_pos < SESSION_MAP_CAPACITY_BYTES);
        assert!(nul_pos > 16000, "有效内容应尽量填满 16KB 缓冲");

        let valid_utf8 = std::str::from_utf8(&buf[..nul_pos]).expect("截断后必须保持合法 UTF-8");
        assert!(valid_utf8.starts_with("SessionStart: 2026-11-27 10:00:00.000 | PID: 42 | Version: 3.0.0\r\n"));
        assert!(valid_utf8.contains("LastActive: 2026-11-27 10:01:00.000\r\n"));
    }
}
