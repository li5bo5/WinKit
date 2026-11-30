/// 待办最大允许行数（对齐 C# `TextInputHelper.MaxLines`）。
pub const MAX_TODO_LINES: usize = 15;

/// 待办单行最小虚拟计费字符数（短行/空行按 15 字计费）。
pub const MAX_CHARS_PER_LINE: usize = 15;

/// 待办最大虚拟总长度（`15 × 15 = 225`）。
pub const MAX_VIRTUAL_TEXT_LENGTH: usize = 225;

/// 剪贴板顶部搜索框字符数上限（对齐 C# `SearchBox MaxLength="9"`）。
pub const MAX_SEARCH_CHARS: usize = 9;

/// 待办文本虚拟长度限制结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoTextLimitResult {
    /// 合法截断后的文本（统一使用 `\r\n` 换行）。
    pub safe_text: String,
    /// 输入是否触发了超限截断。
    pub is_exceeded: bool,
    /// 截断后的虚拟总长度（`0..=225`）。
    pub virtual_length: usize,
    /// 截断后的行数（`1..=15`）。
    pub line_count: usize,
}

/// 精确复刻 C# `Todo/Services/TextInputHelper.LimitTextVirtualLength` 算法。
///
/// - 归一化 `\r\n`、`\r` 与 RichEdit 软换行 `\u{000B}` 为 `\n` 拆分行；
/// - 每行权重 `max(line_utf16_len, 15)`，最多 15 行、虚拟总长最多 225；
/// - 截断时严格按完整 Unicode 标量值（保护 UTF-16 代理对，不切裂 Emoji）。
pub fn limit_todo_virtual_length(text: &str) -> TodoTextLimitResult {
    let normalized = text
        .replace("\r\n", "\n")
        .replace(['\r', '\u{000B}'], "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();

    let mut out = String::with_capacity(normalized.len());
    let mut current_length: usize = 0;
    let mut is_exceeded = false;
    let mut accepted_lines: usize = 0;

    for (i, line) in lines.iter().enumerate() {
        if i >= MAX_TODO_LINES {
            is_exceeded = true;
            break;
        }

        let line_utf16_len: usize = line.chars().map(char::len_utf16).sum();
        let line_weight = line_utf16_len.max(MAX_CHARS_PER_LINE);

        if current_length + line_weight <= MAX_VIRTUAL_TEXT_LENGTH {
            out.push_str(line);
            current_length += line_weight;
            accepted_lines += 1;

            if i + 1 < lines.len() {
                if current_length < MAX_VIRTUAL_TEXT_LENGTH && i + 1 < MAX_TODO_LINES {
                    out.push_str("\r\n");
                } else {
                    is_exceeded = true;
                    break;
                }
            }
        } else {
            is_exceeded = true;
            let remain = MAX_VIRTUAL_TEXT_LENGTH.saturating_sub(current_length);
            if remain > 0 {
                let mut taken = 0usize;
                for ch in line.chars() {
                    let w = ch.len_utf16();
                    if taken + w > remain {
                        break;
                    }
                    out.push(ch);
                    taken += w;
                }
                current_length += taken;
                accepted_lines += 1;
            }
            break;
        }
    }

    TodoTextLimitResult {
        safe_text: out,
        is_exceeded,
        virtual_length: current_length,
        line_count: accepted_lines.max(1),
    }
}

/// 剪贴板顶部搜索框文本截断（单行，最多 `9` 个 UTF-16 单位，剔除换行/制表符等控制字符且不切裂代理对）。
pub fn limit_search_text(text: &str) -> String {
    let mut out = String::new();
    let mut units = 0usize;
    for ch in text.chars() {
        if ch.is_control() || ch == '\u{000B}' {
            continue;
        }
        let w = ch.len_utf16();
        if units + w > MAX_SEARCH_CHARS {
            break;
        }
        out.push(ch);
        units += w;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_soft_line_break_and_counts_short_lines_as_15() {
        let input = "短行1\u{000B}短行2\r\n短行3";
        let res = limit_todo_virtual_length(input);
        assert!(!res.is_exceeded);
        assert_eq!(res.safe_text, "短行1\r\n短行2\r\n短行3");
        assert_eq!(res.virtual_length, 45);
        assert_eq!(res.line_count, 3);
    }

    #[test]
    fn enforces_max_15_lines_and_225_virtual_length() {
        let input = (1..=18)
            .map(|i| format!("L{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let res = limit_todo_virtual_length(&input);
        assert!(res.is_exceeded);
        assert_eq!(res.line_count, 15);
        assert_eq!(res.virtual_length, 225);
        assert!(res.safe_text.ends_with("L15"));
        assert!(!res.safe_text.contains("L16"));
    }

    #[test]
    fn truncates_long_line_without_splitting_utf16_surrogate_pairs() {
        // 先占 14 行短行 = 210，剩余 15 个 UTF-16 单元；写入 8 个 Emoji（每个 2 UTF-16 单元 = 16）
        let mut s = "a\n".repeat(14);
        s.push_str(&"😀".repeat(8));
        let res = limit_todo_virtual_length(&s);
        assert!(res.is_exceeded);
        // 15 单元最多放 7 个 Emoji (14 单元)，第 8 个不会半截截断
        let last_line = res.safe_text.rsplit("\r\n").next().unwrap();
        assert_eq!(last_line.chars().count(), 7);
        assert_eq!(res.virtual_length, 210 + 14);
    }

    #[test]
    fn search_limit_caps_at_9_and_strips_newlines() {
        assert_eq!(limit_search_text("1234567890"), "123456789");
        assert_eq!(limit_search_text("测试\r\n关键词九个字超出"), "测试关键词九个字超");
        assert_eq!(limit_search_text("abc\tdef"), "abcdef");
        // 5 个 Emoji = 10 UTF-16 单元，应安全截成 4 个（8 单元）
        assert_eq!(limit_search_text("😀😀😀😀😀"), "😀😀😀😀");
    }
}
