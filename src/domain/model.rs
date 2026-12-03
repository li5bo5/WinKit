use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static UUID_SEQ: AtomicU64 = AtomicU64::new(1);

/// 生成符合 RFC 4122 v4 格式的 16 字节随机标识（纯标准库实现，无外部依赖）。
fn generate_uuid_v4_bytes() -> [u8; 16] {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = UUID_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());

    let mut s1 = splitmix64((nanos as u64) ^ (pid.rotate_left(17)) ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mut s2 = splitmix64(((nanos >> 64) as u64) ^ s1.rotate_left(31) ^ seq.wrapping_add(0xBF58_476D_1CE4_E5B9));
    // 再次扰动以保证连续调用雪崩效应
    s1 = splitmix64(s1 ^ seq);
    s2 = splitmix64(s2 ^ pid);

    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&s1.to_le_bytes());
    bytes[8..].copy_from_slice(&s2.to_le_bytes());
    // 设置 UUID version = 4 与 RFC 4122 variant = 10xx
    bytes[6] = (bytes[6] & 0x0F) | 0x40;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    bytes
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// 生成标准连字符小写 UUID（对应 C# `Guid.NewGuid().ToString("D")`）。
pub fn new_uuid_v4() -> String {
    let b = generate_uuid_v4_bytes();
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// 生成 32 位无连字符小写 UUID（对应 C# `Guid.NewGuid().ToString("N")`，用于图片缓存文件名）。
pub fn new_uuid_n() -> String {
    let b = generate_uuid_v4_bytes();
    let mut out = String::with_capacity(32);
    for byte in b {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// 获取当前系统本地时区相对 UTC 的秒数偏移（例如 UTC+8 返回 `+28800`）。
pub fn local_utc_offset_secs() -> i64 {
    #[cfg(windows)]
    {
        use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
        let mut tzi = TIME_ZONE_INFORMATION::default();
        let mode = unsafe { GetTimeZoneInformation(&mut tzi) };
        // TIME_ZONE_ID_STANDARD = 1, TIME_ZONE_ID_DAYLIGHT = 2
        let extra = match mode {
            1 => tzi.StandardBias,
            2 => tzi.DaylightBias,
            _ => 0,
        };
        // Windows 规范：UTC = local + (Bias + extra) 分钟
        -i64::from(tzi.Bias + extra) * 60
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// 解析 ISO-8601 时间字符串为 Unix 纳秒时间戳（兼容 C# `DateTime.Now` / `DateTimeOffset.Now`，
/// 支持带 `+08:00`/`+0800`/`-05:00`/`Z` 偏移或无偏移本地时间字符串，以及任意位数小数秒）。
pub fn parse_iso8601_epoch_nanos(s: &str) -> Option<i128> {
    parse_iso8601_epoch_nanos_with_default_offset(s, local_utc_offset_secs())
}

/// 可注入默认本地时区偏移的纯函数解析入口（便于确定性单元测试）。
pub fn parse_iso8601_epoch_nanos_with_default_offset(
    s: &str,
    default_local_offset_secs: i64,
) -> Option<i128> {
    let s = s.trim();
    if !s.is_ascii() || s.len() < 19 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' || (bytes[10] != b'T' && bytes[10] != b' ') {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }

    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: i64 = s[11..13].parse().ok()?;
    let min: i64 = s[14..16].parse().ok()?;
    let sec: i64 = s[17..19].parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let base_secs = days * 86_400 + hour * 3600 + min * 60 + sec;

    // 解析可选小数秒部分（最多取前 9 位纳秒，不足右侧补零）
    let rest = &s[19..];
    let (subsec_nanos, tz_part) = if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let mut nanos: i128 = 0;
        let mut weight: i128 = 100_000_000;
        for &b in after_dot.as_bytes().iter().take(digits.min(9)) {
            nanos += i128::from(b - b'0') * weight;
            weight /= 10;
        }
        (nanos, &after_dot[digits..])
    } else {
        (0, rest)
    };

    let offset_secs: i64 = if tz_part.is_empty() {
        default_local_offset_secs
    } else if tz_part == "Z" || tz_part == "z" {
        0
    } else if tz_part.starts_with('+') || tz_part.starts_with('-') {
        let sign: i64 = if tz_part.starts_with('+') { 1 } else { -1 };
        let tz_bytes = tz_part.as_bytes();
        let (tz_h, tz_m): (i64, i64) = if tz_part.len() >= 6 && tz_bytes[3] == b':' {
            (tz_part[1..3].parse().ok()?, tz_part[4..6].parse().ok()?)
        } else if tz_part.len() >= 5 && tz_bytes[3] != b':' {
            (tz_part[1..3].parse().ok()?, tz_part[3..5].parse().ok()?)
        } else {
            return None;
        };
        if tz_h > 23 || tz_m > 59 {
            return None;
        }
        sign * (tz_h * 3600 + tz_m * 60)
    } else {
        return None;
    };

    Some(i128::from(base_secs - offset_secs) * 1_000_000_000 + subsec_nanos)
}

/// 解析 ISO-8601 时间字符串为 Unix 秒数。
pub fn parse_iso8601_epoch_secs(s: &str) -> Option<i64> {
    parse_iso8601_epoch_nanos(s).map(|ns| ns.div_euclid(1_000_000_000) as i64)
}

/// Howard Hinnant 算法：公历日期转 Unix 纪元天数（1970-01-01 = 0）。
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m_adj = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * m_adj + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// 从 ISO-8601 字符串格式化为 `yyyy-MM-dd HH:mm:ss`（用于回收站历史展示）。
pub fn format_yyyy_mm_dd_hh_mm_ss(iso: &str) -> String {
    let s = iso.trim();
    if s.is_ascii() && s.len() >= 19 {
        format!("{} {}", &s[0..10], &s[11..19])
    } else {
        s.to_string()
    }
}

/// 从 ISO-8601 字符串格式化为 `MM-dd HH:mm`（用于剪贴板列表展示）。
pub fn format_mm_dd_hh_mm(iso: &str) -> String {
    let s = iso.trim();
    if s.is_ascii() && s.len() >= 16 {
        format!("{} {}", &s[5..10], &s[11..16])
    } else {
        s.to_string()
    }
}

/// 格式化对外展示版本号（去掉末尾修订号 `.0`，如 `"3.0.0"` -> `"3.0"`）。
pub fn format_display_version(semver: &str) -> &str {
    semver.strip_suffix(".0").unwrap_or(semver)
}

/// 4 档内容字体大小预设：小 (`12`)、标准 (`13`)、大 (`15`)、特大 (`16`)。
pub const FONT_SIZE_SMALL: i32 = 12;
pub const FONT_SIZE_STANDARD: i32 = 13;
pub const FONT_SIZE_LARGE: i32 = 15;
pub const FONT_SIZE_EXTRA_LARGE: i32 = 16;

/// 全局内容字体大小最小值（DIP）。
pub const MIN_CONTENT_FONT_SIZE: i32 = FONT_SIZE_SMALL;
/// 全局内容字体大小最大值（DIP）。
pub const MAX_CONTENT_FONT_SIZE: i32 = FONT_SIZE_EXTRA_LARGE;
/// 全局内容字体大小默认值（DIP）。
pub const DEFAULT_CONTENT_FONT_SIZE: i32 = FONT_SIZE_STANDARD;

/// 将内容字体大小吸附归一化到最接近的 4 档预设值（`12` / `13` / `15` / `16`）。
pub fn normalize_content_font_size(size: i32) -> i32 {
    match size {
        ..=12 => FONT_SIZE_SMALL,
        13 => FONT_SIZE_STANDARD,
        14..=15 => FONT_SIZE_LARGE,
        _ => FONT_SIZE_EXTRA_LARGE,
    }
}

/// 统一配置文件模型（`Data/settings.jsonl`，兼容 C# `WinKit.Common.AppSettings` 20 个属性及 v3 扩展项）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppSettings {
    pub todo_is_pinned: bool,
    pub todo_is_pass_through: bool,
    pub todo_expanded_display: bool,
    pub tray_double_click_todo_enabled: bool,
    pub recycle_bin_retention_days: i32,
    pub todo_window_left: Option<f64>,
    pub todo_window_top: Option<f64>,
    pub todo_window_width: Option<f64>,
    pub todo_window_height: Option<f64>,
    pub quick_phrase_enabled: bool,
    #[serde(default = "default_quick_phrase_trigger_key")]
    pub quick_phrase_trigger_key: String,
    pub theme_mode: String,
    pub window_opacity: i32,
    #[serde(default = "default_content_font_size")]
    pub content_font_size: i32,
    pub paste_max_items: i32,
    pub paste_enable_text_deduplication: bool,
    pub paste_move_to_top_on_use: bool,
    pub paste_enable_monitoring: bool,
    pub paste_remember_scroll_position: bool,
    pub clipboard_image_retention_days: i32,
    #[serde(rename = "ClipboardImageMaxStorageMB")]
    pub clipboard_image_max_storage_mb: i32,
    pub hotkey_todo_top_toggle: String,
    pub hotkey_clipboard_toggle: String,
}

fn default_quick_phrase_trigger_key() -> String {
    "V".to_string()
}

fn default_content_font_size() -> i32 {
    DEFAULT_CONTENT_FONT_SIZE
}

impl AppSettings {
    /// 将待办主窗静音变更（仅窗口几何与置顶/穿透 6 字段）合并回权威配置，避免覆盖热键或剪贴板设置。
    pub fn merge_todo_window_state(&self, incoming: &AppSettings) -> Self {
        let mut merged = self.clone();
        merged.todo_window_left = incoming.todo_window_left;
        merged.todo_window_top = incoming.todo_window_top;
        merged.todo_window_width = incoming.todo_window_width;
        merged.todo_window_height = incoming.todo_window_height;
        merged.todo_is_pinned = incoming.todo_is_pinned;
        merged.todo_is_pass_through = incoming.todo_is_pass_through;
        merged
    }

    /// 合并偏好设置窗管理的配置字段，保留当前权威待办窗口实时位置与尺寸（防止保存覆盖刚刚执行的“重置布局”或拖拽变更）。
    pub fn merge_preferences_from(&self, incoming: &AppSettings) -> Self {
        let mut merged = incoming.clone();
        merged.content_font_size = normalize_content_font_size(merged.content_font_size);
        merged.todo_window_left = self.todo_window_left;
        merged.todo_window_top = self.todo_window_top;
        merged.todo_window_width = self.todo_window_width;
        merged.todo_window_height = self.todo_window_height;
        merged
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            todo_is_pinned: false,
            todo_is_pass_through: false,
            todo_expanded_display: false,
            tray_double_click_todo_enabled: true,
            recycle_bin_retention_days: 60,
            todo_window_left: None,
            todo_window_top: None,
            todo_window_width: None,
            todo_window_height: None,
            quick_phrase_enabled: true,
            quick_phrase_trigger_key: default_quick_phrase_trigger_key(),
            theme_mode: "System".to_string(),
            window_opacity: 100,
            content_font_size: DEFAULT_CONTENT_FONT_SIZE,
            paste_max_items: 300,
            paste_enable_text_deduplication: true,
            paste_move_to_top_on_use: true,
            paste_enable_monitoring: true,
            paste_remember_scroll_position: false,
            clipboard_image_retention_days: 15,
            clipboard_image_max_storage_mb: 100,
            hotkey_todo_top_toggle: "Ctrl+D".to_string(),
            hotkey_clipboard_toggle: "Win+V".to_string(),
        }
    }
}

/// 待办条目模型（`Data/todos.jsonl`，兼容 C# `WinKit.Todo.Models.TodoItem` 4 个属性并支持已完成态）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TodoItem {
    #[serde(default = "new_uuid_v4")]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub order: i32,
    #[serde(default)]
    pub is_completed: bool,
}

/// 待办回收站条目模型（`Data/recycle_bin.jsonl`，对齐 C# `RecycleBinItem` 4 个属性）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RecycleBinItem {
    #[serde(default = "new_uuid_v4")]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub deleted_at: String,
}

impl RecycleBinItem {
    pub fn formatted_time(&self) -> String {
        format_yyyy_mm_dd_hh_mm_ss(&self.deleted_at)
    }
}

/// 剪贴板条目类型枚举（严格序列化为整数 `0 = Text`, `1 = Image`，对齐 C# `System.Text.Json` 默认行为）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum ClipboardItemType {
    #[default]
    Text = 0,
    Image = 1,
}

impl Serialize for ClipboardItemType {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for ClipboardItemType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let v = u8::deserialize(deserializer)?;
        match v {
            0 => Ok(Self::Text),
            1 => Ok(Self::Image),
            other => Err(serde::de::Error::custom(format!(
                "无效的 ClipboardItemType 枚举值: {other}"
            ))),
        }
    }
}

/// 剪贴板历史条目模型（`Data/clipboard.jsonl`，严格对齐 C# `ClipboardItem` 13 个属性）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ClipboardItem {
    #[serde(default = "new_uuid_v4")]
    pub id: String,
    #[serde(default)]
    pub r#type: ClipboardItemType,
    #[serde(default = "default_content_type_text")]
    pub content_type: String,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub source_app: Option<String>,
    #[serde(default)]
    pub image_path: Option<String>,
    #[serde(default)]
    pub thumbnail_path: Option<String>,
    #[serde(default)]
    pub image_hash: Option<String>,
    #[serde(default)]
    pub image_size: i64,
    #[serde(default)]
    pub image_resolution: Option<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub is_pinned: bool,
    #[serde(default)]
    pub pinned_at: Option<String>,
}

fn default_content_type_text() -> String {
    "Text".to_string()
}

impl ClipboardItem {
    pub fn new_text(content: String, created_at: String) -> Self {
        Self {
            id: new_uuid_v4(),
            r#type: ClipboardItemType::Text,
            content_type: "Text".to_string(),
            content: Some(content),
            source_app: None,
            image_path: None,
            thumbnail_path: None,
            image_hash: None,
            image_size: 0,
            image_resolution: None,
            created_at,
            is_pinned: false,
            pinned_at: None,
        }
    }

    pub fn new_image(
        image_path: String,
        thumbnail_path: String,
        image_hash: String,
        image_size: i64,
        image_resolution: String,
        created_at: String,
    ) -> Self {
        Self {
            id: new_uuid_v4(),
            r#type: ClipboardItemType::Image,
            content_type: "Image".to_string(),
            content: Some(image_path.clone()),
            source_app: None,
            image_path: Some(image_path),
            thumbnail_path: Some(thumbnail_path),
            image_hash: Some(image_hash),
            image_size,
            image_resolution: Some(image_resolution),
            created_at,
            is_pinned: false,
            pinned_at: None,
        }
    }

    pub fn is_image(&self) -> bool {
        self.r#type == ClipboardItemType::Image
    }

    pub fn is_text(&self) -> bool {
        self.r#type == ClipboardItemType::Text
    }

    pub fn formatted_time(&self) -> String {
        format_mm_dd_hh_mm(&self.created_at)
    }

    /// 生成列表摘要文本（对齐 C# `ClipboardItem.DisplayText`）。
    pub fn display_text(&self) -> String {
        if self.is_image() {
            let size_str = if self.image_size > 1024 * 1024 {
                format!("{:.1} MB", self.image_size as f64 / (1024.0 * 1024.0))
            } else {
                format!("{:.0} KB", self.image_size as f64 / 1024.0)
            };
            let res = self.image_resolution.as_deref().unwrap_or("");
            return format!("[图片] {res} · {size_str}");
        }

        let trimmed = self.content.as_deref().unwrap_or("").trim();
        let mut chars = trimmed.chars();
        let mut preview: String = chars.by_ref().take(100).collect();
        if chars.next().is_some() {
            preview.push_str("...");
        }
        preview.replace(['\r', '\n'], " ")
    }
}

/// 常用短语条目模型（`Data/phrases.jsonl`，对齐 C# `QuickPhraseItem` 2 个属性）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct QuickPhraseItem {
    #[serde(default = "new_uuid_v4")]
    pub id: String,
    #[serde(default)]
    pub content: String,
}

impl QuickPhraseItem {
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            id: new_uuid_v4(),
            content: content.into(),
        }
    }

    /// 生成单行截断展示文本（取首行 `Trim()`，若多行且未以 `"..."` 结尾则追加 `"..."`）。
    pub fn display_text(&self) -> String {
        let normalized = self.content.replace("\r\n", "\n");
        let lines: Vec<&str> = normalized.split('\n').collect();
        let first = lines.first().copied().unwrap_or("").trim();
        if lines.len() > 1 && !first.ends_with("...") {
            format!("{first}...")
        } else {
            first.to_string()
        }
    }

    /// 内置默认 3 条常用短语（精确对齐 C# `QuickPhraseManager.ResetToDefaultPhrases`）。
    pub fn default_phrases() -> Vec<Self> {
        vec![
            Self::new("收到，我会尽快处理。"),
            Self::new("您好，我现在正在处理其他事项，稍后回复您。"),
            Self::new("感谢您的反馈与支持。"),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_preserves_all_20_pascal_case_fields_and_explicit_nulls() {
        let default = AppSettings::default();
        let json = serde_json::to_string(&default).expect("序列化 AppSettings 失败");
        assert!(json.contains("\"ClipboardImageMaxStorageMB\":100"));
        assert!(json.contains("\"TodoWindowLeft\":null"));
        assert!(json.contains("\"HotkeyTodoTopToggle\":\"Ctrl+D\""));
        assert!(json.contains("\"HotkeyClipboardToggle\":\"Win+V\""));
        assert!(json.contains("\"ThemeMode\":\"System\""));
        assert!(json.contains("\"ContentFontSize\":13"));
        assert!(json.contains("\"PasteMoveToTopOnUse\":true"));

        let parsed: AppSettings = serde_json::from_str(&json).expect("反序列化 AppSettings 失败");
        assert_eq!(parsed, default);
    }

    #[test]
    fn content_font_size_defaults_to_13_and_snaps_to_four_presets() {
        let legacy: AppSettings =
            serde_json::from_str(r#"{"ThemeMode":"Dark"}"#).expect("兼容旧配置失败");
        assert_eq!(legacy.content_font_size, DEFAULT_CONTENT_FONT_SIZE);
        assert!(legacy.paste_move_to_top_on_use);

        assert_eq!(normalize_content_font_size(8), FONT_SIZE_SMALL);
        assert_eq!(normalize_content_font_size(12), FONT_SIZE_SMALL);
        assert_eq!(normalize_content_font_size(13), FONT_SIZE_STANDARD);
        assert_eq!(normalize_content_font_size(14), FONT_SIZE_LARGE);
        assert_eq!(normalize_content_font_size(15), FONT_SIZE_LARGE);
        assert_eq!(normalize_content_font_size(16), FONT_SIZE_EXTRA_LARGE);
        assert_eq!(normalize_content_font_size(24), FONT_SIZE_EXTRA_LARGE);

        assert_eq!(format_display_version("3.0.0"), "3.0");
        assert_eq!(format_display_version("3.0.1"), "3.0.1");
        assert_eq!(format_display_version("3.1.0"), "3.1");
    }

    #[test]
    fn clipboard_item_serializes_enum_as_integer_and_preserves_unicode_and_nulls() {
        let sample = "\u{feff}{\"Id\":\"11111111-2222-3333-4444-555555555555\",\"Type\":1,\"ContentType\":\"Image\",\"Content\":\"C:\\\\WinKit\\\\Data\\\\clipboard\\\\images\\\\abc.png\",\"SourceApp\":null,\"ImagePath\":\"C:\\\\WinKit\\\\Data\\\\clipboard\\\\images\\\\abc.png\",\"ThumbnailPath\":\"C:\\\\WinKit\\\\Data\\\\clipboard\\\\thumbnails\\\\abc_thumb.png\",\"ImageHash\":\"ABCDEF0123456789\",\"ImageSize\":1572864,\"ImageResolution\":\"1920×1080\",\"CreatedAt\":\"2026-11-26T15:30:00.1234567+08:00\",\"IsPinned\":true,\"PinnedAt\":\"2026-11-26T15:31:00+08:00\"}";
        let trimmed = sample.trim_start_matches('\u{feff}');
        let item: ClipboardItem = serde_json::from_str(trimmed).expect("反序列化图片项失败");
        assert_eq!(item.r#type, ClipboardItemType::Image);
        assert!(item.is_image());
        assert_eq!(item.display_text(), "[图片] 1920×1080 · 1.5 MB");
        assert_eq!(item.formatted_time(), "11-26 15:30");

        let re_json = serde_json::to_string(&item).expect("再序列化失败");
        assert!(re_json.contains("\"Type\":1"));
        assert!(re_json.contains("\"SourceApp\":null"));
        assert!(re_json.contains("1920×1080"));
    }

    #[test]
    fn quick_phrase_missing_id_generates_uuid_and_formats_multiline_display() {
        let raw = r#"{"Content":"第一行内容\r\n第二行内容"}"#;
        let item: QuickPhraseItem = serde_json::from_str(raw).expect("解析手写短语失败");
        assert_eq!(item.id.len(), 36);
        assert_eq!(item.display_text(), "第一行内容...");
    }

    #[test]
    fn parses_iso8601_with_and_without_offset_and_rejects_non_ascii_without_panic() {
        let t1 = parse_iso8601_epoch_secs("2026-11-26T15:30:00.1234567+08:00").unwrap();
        let t2 = parse_iso8601_epoch_secs("2026-11-26T07:30:00Z").unwrap();
        assert_eq!(t1, t2);

        // 支持 5 字节无冒号偏移 +0800
        let t_compact = parse_iso8601_epoch_secs("2026-11-26T15:30:00+0800").unwrap();
        assert_eq!(t_compact, t1);

        // 无偏移本地时间应按指定本地偏移（+08:00 = +28800s）解析，与带 +08:00 等价
        let t_local_ns =
            parse_iso8601_epoch_nanos_with_default_offset("2026-11-26T15:30:00", 8 * 3600).unwrap();
        assert_eq!(t_local_ns.div_euclid(1_000_000_000) as i64, t1);

        // 多字节 UTF-8 脏字符串绝不触发 slice panic
        let dirty = "中文脏时间戳数据超过二十字节测试";
        assert!(parse_iso8601_epoch_nanos(dirty).is_none());
        assert_eq!(format_yyyy_mm_dd_hh_mm_ss(dirty), dirty);
        assert_eq!(format_mm_dd_hh_mm(dirty), dirty);
    }
}
