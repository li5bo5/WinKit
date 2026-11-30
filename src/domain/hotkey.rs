/// `vv` 双击唤出常用短语的间隔阈值（毫秒，对齐 C# `VV_INTERVAL_THRESHOLD_MS = 350`）。
pub const VV_INTERVAL_THRESHOLD_MS: i64 = 350;

/// 常用虚拟键码常量（与 Win32 `VK_*` 一致，不依赖 `windows` crate）。
pub const VK_BACK: u32 = 0x08;
pub const VK_TAB: u32 = 0x09;
pub const VK_RETURN: u32 = 0x0D;
pub const VK_ESCAPE: u32 = 0x1B;
pub const VK_SPACE: u32 = 0x20;
pub const VK_PRIOR: u32 = 0x21;
pub const VK_NEXT: u32 = 0x22;
pub const VK_END: u32 = 0x23;
pub const VK_HOME: u32 = 0x24;
pub const VK_LEFT: u32 = 0x25;
pub const VK_UP: u32 = 0x26;
pub const VK_RIGHT: u32 = 0x27;
pub const VK_DOWN: u32 = 0x28;
pub const VK_INSERT: u32 = 0x2D;
pub const VK_DELETE: u32 = 0x2E;
pub const VK_V: u32 = 0x56;

/// 全局快捷键五元组描述（对齐 C# `HotkeyDescriptor`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HotkeyDescriptor {
    pub vk_code: u32,
    pub win: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl HotkeyDescriptor {
    /// 解析快捷键字符串（如 `"Ctrl+D"`、`"Win+V"`、`"Win+Shift+F12"`）。
    pub fn parse(text: &str) -> Option<Self> {
        let mut win = false;
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut key_token: Option<&str> = None;

        for raw in text.split('+') {
            let token = raw.trim();
            if token.is_empty() {
                continue;
            }
            match token.to_ascii_uppercase().as_str() {
                "WIN" | "LWIN" | "RWIN" | "WINDOWS" | "META" | "SUPER" => win = true,
                "CTRL" | "CONTROL" | "LCTRL" | "RCTRL" => ctrl = true,
                "ALT" | "MENU" | "LALT" | "RALT" => alt = true,
                "SHIFT" | "LSHIFT" | "RSHIFT" => shift = true,
                _ => {
                    if key_token.is_some() {
                        return None;
                    }
                    key_token = Some(token);
                }
            }
        }

        let vk_code = name_to_vk(key_token?)?;
        Some(Self {
            vk_code,
            win,
            ctrl,
            alt,
            shift,
        })
    }

    /// 格式化为标准字符串，固定修饰键顺序：`Win+` → `Ctrl+` → `Alt+` → `Shift+` → `{KeyName}`。
    pub fn format(&self) -> Option<String> {
        let key_name = vk_to_name(self.vk_code)?;
        let mut parts = Vec::with_capacity(5);
        if self.win {
            parts.push("Win");
        }
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        parts.push(key_name);
        Some(parts.join("+"))
    }

    /// 校验是否包含至少一个修饰键或为 F1~F24 功能键（禁止纯字符/导航单键）。
    pub fn has_valid_modifier_or_function_key(&self) -> bool {
        self.win || self.ctrl || self.alt || self.shift || (0x70..=0x87).contains(&self.vk_code)
    }

    /// 判断两个热键五元组是否完全冲突。
    pub fn conflicts_with(&self, other: &Self) -> bool {
        self == other
    }
}

/// OEM 符号键统一映射表：(vk, 标准展示名, 常规字符, Shift 上档字符, WPF/Windows 别名切片)。
const OEM_KEY_TABLE: &[(u32, &str, u8, u8, &[&str])] = &[
    (0xC0, "`", b'`', b'~', &["OEM3", "OEMTILDE"]),
    (0xBD, "-", b'-', b'_', &["OEMMINUS"]),
    (0xBB, "=", b'=', b'+', &["OEMPLUS"]),
    (0xDB, "[", b'[', b'{', &["OEM4", "OEMOPENBRACKETS"]),
    (0xDD, "]", b']', b'}', &["OEM6", "OEMCLOSEBRACKETS"]),
    (0xBA, ";", b';', b':', &["OEM1", "OEMSEMICOLON"]),
    (0xDE, "'", b'\'', b'"', &["OEM7", "OEMQUOTES"]),
    (0xBC, ",", b',', b'<', &["OEMCOMMA"]),
    (0xBE, ".", b'.', b'>', &["OEMPERIOD"]),
    (0xBF, "/", b'/', b'?', &["OEM2", "OEMQUESTION"]),
    (0xDC, "\\", b'\\', b'|', &["OEM5", "OEMPIPE"]),
];

/// 虚拟键码转标准显示名（与 [`name_to_vk`] 严格对称）。
pub fn vk_to_name(vk: u32) -> Option<&'static str> {
    if let Some(&(_, name, _, _, _)) = OEM_KEY_TABLE.iter().find(|&&(code, ..)| code == vk) {
        return Some(name);
    }
    match vk {
        0x41 => Some("A"),
        0x42 => Some("B"),
        0x43 => Some("C"),
        0x44 => Some("D"),
        0x45 => Some("E"),
        0x46 => Some("F"),
        0x47 => Some("G"),
        0x48 => Some("H"),
        0x49 => Some("I"),
        0x4A => Some("J"),
        0x4B => Some("K"),
        0x4C => Some("L"),
        0x4D => Some("M"),
        0x4E => Some("N"),
        0x4F => Some("O"),
        0x50 => Some("P"),
        0x51 => Some("Q"),
        0x52 => Some("R"),
        0x53 => Some("S"),
        0x54 => Some("T"),
        0x55 => Some("U"),
        0x56 => Some("V"),
        0x57 => Some("W"),
        0x58 => Some("X"),
        0x59 => Some("Y"),
        0x5A => Some("Z"),
        0x30 => Some("0"),
        0x31 => Some("1"),
        0x32 => Some("2"),
        0x33 => Some("3"),
        0x34 => Some("4"),
        0x35 => Some("5"),
        0x36 => Some("6"),
        0x37 => Some("7"),
        0x38 => Some("8"),
        0x39 => Some("9"),
        0x60 => Some("NumPad0"),
        0x61 => Some("NumPad1"),
        0x62 => Some("NumPad2"),
        0x63 => Some("NumPad3"),
        0x64 => Some("NumPad4"),
        0x65 => Some("NumPad5"),
        0x66 => Some("NumPad6"),
        0x67 => Some("NumPad7"),
        0x68 => Some("NumPad8"),
        0x69 => Some("NumPad9"),
        0x70 => Some("F1"),
        0x71 => Some("F2"),
        0x72 => Some("F3"),
        0x73 => Some("F4"),
        0x74 => Some("F5"),
        0x75 => Some("F6"),
        0x76 => Some("F7"),
        0x77 => Some("F8"),
        0x78 => Some("F9"),
        0x79 => Some("F10"),
        0x7A => Some("F11"),
        0x7B => Some("F12"),
        0x7C => Some("F13"),
        0x7D => Some("F14"),
        0x7E => Some("F15"),
        0x7F => Some("F16"),
        0x80 => Some("F17"),
        0x81 => Some("F18"),
        0x82 => Some("F19"),
        0x83 => Some("F20"),
        0x84 => Some("F21"),
        0x85 => Some("F22"),
        0x86 => Some("F23"),
        0x87 => Some("F24"),
        VK_SPACE => Some("Space"),
        VK_TAB => Some("Tab"),
        VK_BACK => Some("Backspace"),
        VK_RETURN => Some("Enter"),
        VK_DELETE => Some("Delete"),
        VK_INSERT => Some("Insert"),
        VK_HOME => Some("Home"),
        VK_END => Some("End"),
        VK_PRIOR => Some("PageUp"),
        VK_NEXT => Some("PageDown"),
        VK_LEFT => Some("Left"),
        VK_UP => Some("Up"),
        VK_RIGHT => Some("Right"),
        VK_DOWN => Some("Down"),
        VK_ESCAPE => Some("Esc"),
        _ => None,
    }
}

/// 键名字符串转 Win32 虚拟键码（兼容 C# `KeyboardHookService.Parse` 全量别名）。
pub fn name_to_vk(name: &str) -> Option<u32> {
    let trimmed = name.trim();
    if trimmed.len() == 1 {
        let ch = trimmed.as_bytes()[0];
        if ch.is_ascii_alphabetic() {
            return Some(u32::from(ch.to_ascii_uppercase()));
        }
        if ch.is_ascii_digit() {
            return Some(u32::from(ch));
        }
        return OEM_KEY_TABLE
            .iter()
            .find(|&&(_, _, base, shifted, _)| ch == base || ch == shifted)
            .map(|&(vk, ..)| vk);
    }

    let upper = trimmed.to_ascii_uppercase();
    if let Some(d) = upper.strip_prefix('D')
        && d.len() == 1
        && d.as_bytes()[0].is_ascii_digit()
    {
        return Some(u32::from(d.as_bytes()[0]));
    }
    if let Some(n) = upper.strip_prefix("NUMPAD")
        && n.len() == 1
        && n.as_bytes()[0].is_ascii_digit()
    {
        return Some(0x60 + u32::from(n.as_bytes()[0] - b'0'));
    }
    if let Some(f) = upper.strip_prefix('F')
        && let Ok(num) = f.parse::<u32>()
        && (1..=24).contains(&num)
    {
        return Some(0x70 + num - 1);
    }

    if let Some(&(vk, ..)) = OEM_KEY_TABLE
        .iter()
        .find(|&&(_, _, _, _, aliases)| aliases.contains(&upper.as_str()))
    {
        return Some(vk);
    }

    match upper.as_str() {
        "SPACE" => Some(VK_SPACE),
        "TAB" => Some(VK_TAB),
        "BACKSPACE" | "BACK" => Some(VK_BACK),
        "ENTER" | "RETURN" => Some(VK_RETURN),
        "DELETE" | "DEL" => Some(VK_DELETE),
        "INSERT" | "INS" => Some(VK_INSERT),
        "HOME" => Some(VK_HOME),
        "END" => Some(VK_END),
        "PAGEUP" | "PGUP" | "PRIOR" => Some(VK_PRIOR),
        "PAGEDOWN" | "PGDN" | "NEXT" => Some(VK_NEXT),
        "LEFT" => Some(VK_LEFT),
        "UP" => Some(VK_UP),
        "RIGHT" => Some(VK_RIGHT),
        "DOWN" => Some(VK_DOWN),
        "ESC" | "ESCAPE" => Some(VK_ESCAPE),
        _ => None,
    }
}

/// 常用短语双连击状态机动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoubleVAction {
    /// 放行按键给系统与其他应用。
    PassThrough,
    /// 拦截并吃掉第 2 个物理触发键，触发后台退格与常用短语弹窗。
    TriggerAndConsume,
}

/// 判断虚拟键码是否为合法的常用短语连击触发单键（字母 `A`~`Z`、主键盘数字 `0`~`9` 或标点符号键）。
pub fn is_valid_quick_phrase_trigger_vk(vk: u32) -> bool {
    (0x41..=0x5A).contains(&vk)
        || (0x30..=0x39).contains(&vk)
        || OEM_KEY_TABLE.iter().any(|&(code, ..)| code == vk)
}

/// 解析常用短语连击触发键字符串为合法虚拟键码（非法或空串时安全回退 `VK_V`）。
pub fn parse_quick_phrase_trigger_vk(key: &str) -> u32 {
    name_to_vk(key)
        .filter(|&vk| is_valid_quick_phrase_trigger_vk(vk))
        .unwrap_or(VK_V)
}

/// 将常用短语触发键格式化为规范存储名（如 `"V"`、`";"`、`` "`" ``）。
pub fn normalize_quick_phrase_trigger_key(key: &str) -> &'static str {
    let vk = parse_quick_phrase_trigger_vk(key);
    vk_to_name(vk).unwrap_or("V")
}

/// 生成偏好设置展示用的连击字符对（如 `"vv"`、`"uu"`、`";;"`、`` "``" ``）。
pub fn format_quick_phrase_trigger_pair(key: &str) -> String {
    let norm = normalize_quick_phrase_trigger_key(key);
    let ch = norm.to_ascii_lowercase();
    format!("{ch}{ch}")
}

/// 中文输入态双连击呼出常用短语纯状态机（支持自定义目标单键，默认 `VK_V`）。
#[derive(Debug, Clone)]
pub struct DoubleVStateMachine {
    target_vk: u32,
    last_v_down_ms: i64,
    v_key_was_released: bool,
}

impl Default for DoubleVStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl DoubleVStateMachine {
    pub const fn new() -> Self {
        Self {
            target_vk: VK_V,
            last_v_down_ms: 0,
            v_key_was_released: true,
        }
    }

    /// 更新连击目标虚拟键（切换目标键时自动复位连击与抬起状态）。
    pub fn set_target_vk(&mut self, vk: u32) {
        let next = if is_valid_quick_phrase_trigger_vk(vk) {
            vk
        } else {
            VK_V
        };
        if self.target_vk != next {
            self.target_vk = next;
            self.last_v_down_ms = 0;
            self.v_key_was_released = true;
        }
    }

    /// 复位连击记录（热键/Esc/导航键被拦截消耗时调用，防止隔着热键误触发连击）。
    pub fn reset(&mut self) {
        self.last_v_down_ms = 0;
    }

    /// 检查当前触发键是否处于已抬起状态（用于在发跨进程 IME 查询前零成本跳过长按自动重复）。
    pub fn is_trigger_key_released(&self, vk: u32) -> bool {
        vk == self.target_vk && self.v_key_was_released
    }

    /// 处理物理键抬起事件（仅目标键抬起后才允许下一次有效计数，防止长按自动重复）。
    pub fn on_key_up(&mut self, vk: u32) {
        if vk == self.target_vk {
            self.v_key_was_released = true;
        }
    }

    /// 处理物理键按下事件。
    pub fn on_key_down(
        &mut self,
        vk: u32,
        has_any_modifier: bool,
        quick_phrase_enabled: bool,
        is_chinese_mode: bool,
        is_self_foreground: bool,
        now_ms: i64,
    ) -> DoubleVAction {
        if !quick_phrase_enabled || has_any_modifier {
            self.last_v_down_ms = 0;
            return DoubleVAction::PassThrough;
        }

        if vk != self.target_vk {
            self.last_v_down_ms = 0;
            return DoubleVAction::PassThrough;
        }

        // 防长按自动重复：未经历物理 KEYUP 的重复 KEYDOWN 全部忽略
        if !self.v_key_was_released {
            return DoubleVAction::PassThrough;
        }
        self.v_key_was_released = false;

        let interval = now_ms - self.last_v_down_ms;
        if self.last_v_down_ms > 0 && interval > 0 && interval <= VV_INTERVAL_THRESHOLD_MS {
            self.last_v_down_ms = 0;
            if !is_self_foreground && is_chinese_mode {
                return DoubleVAction::TriggerAndConsume;
            }
            return DoubleVAction::PassThrough;
        }

        // 第 1 次按下目标键：仅当前台处于中文输入态时记录时间戳
        if is_chinese_mode && !is_self_foreground {
            self.last_v_down_ms = now_ms;
        } else {
            self.last_v_down_ms = 0;
        }
        DoubleVAction::PassThrough
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_roundtrips_all_modifiers_and_aliases() {
        let d = HotkeyDescriptor::parse("Shift+Ctrl+Win+Alt+D5").expect("解析失败");
        assert_eq!(d.format().as_deref(), Some("Win+Ctrl+Alt+Shift+5"));
        assert!(d.has_valid_modifier_or_function_key());

        let f12 = HotkeyDescriptor::parse("F12").expect("解析 F12 失败");
        assert!(f12.has_valid_modifier_or_function_key());
        assert_eq!(f12.format().as_deref(), Some("F12"));

        let bare_a = HotkeyDescriptor::parse("A").expect("解析 A 失败");
        assert!(!bare_a.has_valid_modifier_or_function_key());

        let oem = HotkeyDescriptor::parse("Ctrl+OemTilde").expect("解析 OEM 失败");
        assert_eq!(oem.format().as_deref(), Some("Ctrl+`"));
        assert_eq!(HotkeyDescriptor::parse("Ctrl+`"), Some(oem));

        let pgdn = HotkeyDescriptor::parse("Alt+PgDn").unwrap();
        assert_eq!(pgdn.format().as_deref(), Some("Alt+PageDown"));
    }

    #[test]
    fn double_v_triggers_within_350ms_and_rejects_hold_repeat_or_english_or_self() {
        let mut sm = DoubleVStateMachine::new();

        // 1. 正常中文态 200ms 内双击 -> 触发
        assert_eq!(
            sm.on_key_down(VK_V, false, true, true, false, 1000),
            DoubleVAction::PassThrough
        );
        // 长按重复（未 key_up）不触发
        assert_eq!(
            sm.on_key_down(VK_V, false, true, true, false, 1100),
            DoubleVAction::PassThrough
        );
        sm.on_key_up(VK_V);
        assert_eq!(
            sm.on_key_down(VK_V, false, true, true, false, 1250),
            DoubleVAction::TriggerAndConsume
        );
        sm.on_key_up(VK_V);

        // 2. 超过 350ms 不触发
        assert_eq!(
            sm.on_key_down(VK_V, false, true, true, false, 2000),
            DoubleVAction::PassThrough
        );
        sm.on_key_up(VK_V);
        assert_eq!(
            sm.on_key_down(VK_V, false, true, true, false, 2351),
            DoubleVAction::PassThrough
        );
        sm.on_key_up(VK_V);

        // 3. 中间插入其他键打断
        assert_eq!(
            sm.on_key_down(VK_V, false, true, true, false, 3000),
            DoubleVAction::PassThrough
        );
        sm.on_key_up(VK_V);
        assert_eq!(
            sm.on_key_down(0x41, false, true, true, false, 3050),
            DoubleVAction::PassThrough
        );
        assert_eq!(
            sm.on_key_down(VK_V, false, true, true, false, 3100),
            DoubleVAction::PassThrough
        );
        sm.on_key_up(VK_V);

        // 4. 英文态或自身前台不触发
        assert_eq!(
            sm.on_key_down(VK_V, false, true, false, false, 4000),
            DoubleVAction::PassThrough
        );
        sm.on_key_up(VK_V);
        assert_eq!(
            sm.on_key_down(VK_V, false, true, false, false, 4100),
            DoubleVAction::PassThrough
        );
        sm.on_key_up(VK_V);

        assert_eq!(
            sm.on_key_down(VK_V, false, true, true, true, 5000),
            DoubleVAction::PassThrough
        );
        sm.on_key_up(VK_V);
        assert_eq!(
            sm.on_key_down(VK_V, false, true, true, true, 5100),
            DoubleVAction::PassThrough
        );
    }

    #[test]
    fn custom_quick_phrase_trigger_key_validates_and_triggers_in_chinese_mode() {
        assert!(is_valid_quick_phrase_trigger_vk(0x55)); // U
        assert!(is_valid_quick_phrase_trigger_vk(0xBA)); // ;
        assert!(is_valid_quick_phrase_trigger_vk(0xC0)); // `
        assert!(!is_valid_quick_phrase_trigger_vk(VK_SPACE));
        assert!(!is_valid_quick_phrase_trigger_vk(VK_RETURN));
        assert!(!is_valid_quick_phrase_trigger_vk(0x70)); // F1

        assert_eq!(parse_quick_phrase_trigger_vk(";"), 0xBA);
        assert_eq!(parse_quick_phrase_trigger_vk("Enter"), VK_V);
        assert_eq!(format_quick_phrase_trigger_pair("u"), "uu");
        assert_eq!(format_quick_phrase_trigger_pair(";"), ";;");

        let mut sm = DoubleVStateMachine::new();
        let semi_vk = parse_quick_phrase_trigger_vk(";");
        sm.set_target_vk(semi_vk);

        // 旧键 V 不再触发
        assert_eq!(sm.on_key_down(VK_V, false, true, true, false, 1000), DoubleVAction::PassThrough);
        sm.on_key_up(VK_V);
        assert_eq!(sm.on_key_down(VK_V, false, true, true, false, 1100), DoubleVAction::PassThrough);

        // 自定义键 `;` 在中文态 350ms 内连按两次触发
        assert_eq!(sm.on_key_down(semi_vk, false, true, true, false, 2000), DoubleVAction::PassThrough);
        sm.on_key_up(semi_vk);
        assert_eq!(
            sm.on_key_down(semi_vk, false, true, true, false, 2180),
            DoubleVAction::TriggerAndConsume
        );
        sm.on_key_up(semi_vk);

        // 英文态仍不触发
        assert_eq!(sm.on_key_down(semi_vk, false, true, false, false, 3000), DoubleVAction::PassThrough);
        sm.on_key_up(semi_vk);
        assert_eq!(sm.on_key_down(semi_vk, false, true, false, false, 3100), DoubleVAction::PassThrough);
    }
}
