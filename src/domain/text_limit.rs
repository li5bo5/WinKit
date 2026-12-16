pub const MAX_TODO_LINES: usize = 15;

pub const MAX_CHARS_PER_LINE: usize = 15;

pub const MAX_VIRTUAL_TEXT_LENGTH: usize = 225;

pub const MAX_SEARCH_CHARS: usize = 9;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoTextLimitResult {
    pub safe_text: String,
    pub is_exceeded: bool,
    pub virtual_length: usize,
    pub line_count: usize,
}

pub fn limit_todo_virtual_length(text: &str) -> TodoTextLimitResult {
    let normalized = text
        .replace("\r\n", "\n")
        // \u{000B} 为 RichEdit 软换行符，与 \r\n/\r 一并归一化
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
        let mut s = "a\n".repeat(14);
        s.push_str(&"😀".repeat(8));
        let res = limit_todo_virtual_length(&s);
        assert!(res.is_exceeded);
        let last_line = res.safe_text.rsplit("\r\n").next().unwrap();
        assert_eq!(last_line.chars().count(), 7);
        assert_eq!(res.virtual_length, 210 + 14);
    }

    #[test]
    fn search_limit_caps_at_9_and_strips_newlines() {
        assert_eq!(limit_search_text("1234567890"), "123456789");
        assert_eq!(limit_search_text("测试\r\n关键词九个字超出"), "测试关键词九个字超");
        assert_eq!(limit_search_text("abc\tdef"), "abcdef");
        assert_eq!(limit_search_text("😀😀😀😀😀"), "😀😀😀😀");
    }
}
