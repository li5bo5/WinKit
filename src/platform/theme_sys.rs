use std::path::Path;

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::{PCWSTR, w};

use crate::platform::win_layer::encode_str_wide_nul;

/// 构造标准 `D2D1_COLOR_F`（0..=255 RGB 与 0.0..=1.0 Alpha）。
#[inline]
pub fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a,
    }
}

/// 构造 `D2D1_COLOR_F`（ARGB 均为 0..=255）。
#[inline]
pub fn argb_u8(a: u8, r: u8, g: u8, b: u8) -> D2D1_COLOR_F {
    rgba(r, g, b, f32::from(a) / 255.0)
}

/// 将系统强调色以极低权重柔和混入中性基底（模拟 Windows 11 Mica 微妙染色，避免整窗高饱和刺眼）。
#[inline]
pub fn blend_mica_tint(neutral: (u8, u8, u8), accent: (u8, u8, u8), weight: f32) -> (u8, u8, u8) {
    let w = weight.clamp(0.0, 1.0);
    let mix = |n: u8, a: u8| -> u8 {
        (f32::from(n) * (1.0 - w) + f32::from(a) * w)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    (mix(neutral.0, accent.0), mix(neutral.1, accent.1), mix(neutral.2, accent.2))
}

/// 窗口纯半透明背景不透明度曲线（对齐 v2 `ThemeManager`：`alpha = clamp(floor(240 * opacity / 100), 30, 255) / 255`）。
#[inline]
pub fn compute_window_bg_alpha(window_opacity: i32) -> f32 {
    let pct = window_opacity.clamp(40, 100) as f32 / 100.0;
    let alpha_u8 = (240.0 * pct).floor().clamp(30.0, 255.0);
    alpha_u8 / 255.0
}

/// 全局语义色板（收口纯半透明主题色与各控件交互色，避免硬编码散落）。
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub window_bg: D2D1_COLOR_F,
    pub window_border: D2D1_COLOR_F,
    pub window_top_highlight: D2D1_COLOR_F,
    pub text_primary: D2D1_COLOR_F,
    pub text_secondary: D2D1_COLOR_F,
    pub text_tertiary: D2D1_COLOR_F,
    pub text_placeholder: D2D1_COLOR_F,
    pub text_on_brand: D2D1_COLOR_F,
    pub text_on_danger: D2D1_COLOR_F,
    pub item_hover: D2D1_COLOR_F,
    pub item_selected: D2D1_COLOR_F,
    pub item_pressed: D2D1_COLOR_F,
    pub input_bg: D2D1_COLOR_F,
    pub input_border: D2D1_COLOR_F,
    pub input_focus_border: D2D1_COLOR_F,
    pub control_bg: D2D1_COLOR_F,
    pub control_hover_bg: D2D1_COLOR_F,
    pub control_border: D2D1_COLOR_F,
    pub control_hover_border: D2D1_COLOR_F,
    pub control_bottom_border: D2D1_COLOR_F,
    pub focus_fill: D2D1_COLOR_F,
    pub card_bg: D2D1_COLOR_F,
    pub card_border: D2D1_COLOR_F,
    pub card_divider: D2D1_COLOR_F,
    pub dropdown_bg: D2D1_COLOR_F,
    pub separator: D2D1_COLOR_F,
    pub btn_hover: D2D1_COLOR_F,
    pub btn_pressed: D2D1_COLOR_F,
    pub toggle_off_border: D2D1_COLOR_F,
    pub toggle_off_knob: D2D1_COLOR_F,
    pub scrollbar_thumb: D2D1_COLOR_F,
    pub topmost_accent_line: D2D1_COLOR_F,
    pub brand: D2D1_COLOR_F,
    pub brand_hover: D2D1_COLOR_F,
    pub brand_pressed: D2D1_COLOR_F,
    pub accent_text: D2D1_COLOR_F,
    pub danger_hover: D2D1_COLOR_F,
    pub danger_pressed: D2D1_COLOR_F,
    pub danger_soft_bg: D2D1_COLOR_F,
    pub danger_border: D2D1_COLOR_F,
    pub error_text: D2D1_COLOR_F,
    pub warning_bg: D2D1_COLOR_F,
    pub warning_text: D2D1_COLOR_F,
}

impl ThemePalette {
    /// 根据主题模式（`"System"` / `"Light"` / `"Dark"`）与窗口不透明度（`40..=100`）解析完整语义色板。
    pub fn resolve(theme_mode: &str, window_opacity: i32) -> Self {
        let (base_rgb, is_dark) = resolve_base_color_and_darkness(theme_mode);
        Self::from_base(base_rgb, is_dark, window_opacity)
    }

    /// 根据已知基色与深浅色生成语义色板（纯函数，可用于单元测试）。
    pub fn from_base(base_rgb: (u8, u8, u8), is_dark: bool, window_opacity: i32) -> Self {
        let bg_alpha = compute_window_bg_alpha(window_opacity);
        let window_bg = rgba(base_rgb.0, base_rgb.1, base_rgb.2, bg_alpha);

        if is_dark {
            Self {
                is_dark: true,
                window_bg,
                window_border: rgba(255, 255, 255, 0.12),
                window_top_highlight: rgba(255, 255, 255, 0.22),
                text_primary: argb_u8(255, 245, 246, 248),
                text_secondary: argb_u8(255, 174, 180, 190),
                text_tertiary: argb_u8(255, 125, 131, 142),
                text_placeholder: rgba(255, 255, 255, 0.44),
                text_on_brand: rgba(11, 21, 32, 1.0),
                text_on_danger: rgba(255, 255, 255, 1.0),
                item_hover: rgba(255, 255, 255, 0.06),
                item_selected: rgba(255, 255, 255, 0.105),
                item_pressed: rgba(255, 255, 255, 0.135),
                input_bg: rgba(255, 255, 255, 0.065),
                input_border: rgba(255, 255, 255, 0.11),
                input_focus_border: rgba(76, 194, 255, 0.56),
                control_bg: rgba(255, 255, 255, 0.07),
                control_hover_bg: rgba(255, 255, 255, 0.11),
                control_border: rgba(255, 255, 255, 0.11),
                control_hover_border: rgba(255, 255, 255, 0.21),
                control_bottom_border: rgba(0, 0, 0, 0.36),
                focus_fill: rgba(76, 194, 255, 0.11),
                card_bg: rgba(255, 255, 255, 0.052),
                card_border: rgba(255, 255, 255, 0.088),
                card_divider: rgba(255, 255, 255, 0.06),
                dropdown_bg: rgba(40, 43, 49, 0.98),
                separator: rgba(255, 255, 255, 0.085),
                btn_hover: rgba(255, 255, 255, 0.09),
                btn_pressed: rgba(255, 255, 255, 0.16),
                toggle_off_border: rgba(255, 255, 255, 0.48),
                toggle_off_knob: rgba(255, 255, 255, 0.78),
                scrollbar_thumb: argb_u8(84, 255, 255, 255),
                topmost_accent_line: rgba(76, 194, 255, 0.88),
                brand: rgba(76, 194, 255, 1.0),
                brand_hover: rgba(102, 204, 255, 1.0),
                brand_pressed: rgba(56, 174, 236, 1.0),
                accent_text: rgba(96, 205, 255, 1.0),
                danger_hover: rgba(224, 62, 62, 0.92),
                danger_pressed: rgba(190, 42, 42, 0.96),
                danger_soft_bg: rgba(239, 68, 68, 0.16),
                danger_border: rgba(248, 113, 113, 0.55),
                error_text: rgba(248, 113, 113, 1.0),
                warning_bg: rgba(245, 158, 11, 0.20),
                warning_text: rgba(252, 211, 77, 1.0),
            }
        } else {
            Self {
                is_dark: false,
                window_bg,
                window_border: rgba(0, 0, 0, 0.11),
                window_top_highlight: rgba(255, 255, 255, 0.68),
                text_primary: argb_u8(255, 26, 26, 26),
                text_secondary: argb_u8(255, 92, 95, 102),
                text_tertiary: argb_u8(255, 132, 137, 146),
                text_placeholder: rgba(0, 0, 0, 0.46),
                text_on_brand: rgba(255, 255, 255, 1.0),
                text_on_danger: rgba(255, 255, 255, 1.0),
                item_hover: rgba(0, 0, 0, 0.045),
                item_selected: rgba(0, 0, 0, 0.075),
                item_pressed: rgba(0, 0, 0, 0.095),
                input_bg: rgba(255, 255, 255, 0.88),
                input_border: rgba(0, 0, 0, 0.10),
                input_focus_border: rgba(0, 103, 192, 0.52),
                control_bg: rgba(255, 255, 255, 0.86),
                control_hover_bg: rgba(249, 250, 252, 0.98),
                control_border: rgba(0, 0, 0, 0.09),
                control_hover_border: rgba(0, 0, 0, 0.17),
                control_bottom_border: rgba(0, 0, 0, 0.22),
                focus_fill: rgba(0, 103, 192, 0.07),
                card_bg: rgba(255, 255, 255, 0.72),
                card_border: rgba(0, 0, 0, 0.078),
                card_divider: rgba(0, 0, 0, 0.055),
                dropdown_bg: rgba(252, 252, 254, 0.98),
                separator: rgba(0, 0, 0, 0.07),
                btn_hover: rgba(0, 0, 0, 0.055),
                btn_pressed: rgba(0, 0, 0, 0.105),
                toggle_off_border: rgba(0, 0, 0, 0.46),
                toggle_off_knob: rgba(0, 0, 0, 0.62),
                scrollbar_thumb: argb_u8(84, 0, 0, 0),
                topmost_accent_line: rgba(0, 103, 192, 0.85),
                brand: rgba(0, 103, 192, 1.0),
                brand_hover: rgba(18, 118, 204, 1.0),
                brand_pressed: rgba(0, 86, 162, 1.0),
                accent_text: rgba(0, 95, 184, 1.0),
                danger_hover: rgba(216, 44, 44, 0.90),
                danger_pressed: rgba(185, 28, 28, 0.96),
                danger_soft_bg: rgba(220, 38, 38, 0.08),
                danger_border: rgba(220, 38, 38, 0.45),
                error_text: rgba(220, 38, 38, 1.0),
                warning_bg: rgba(254, 243, 199, 0.92),
                warning_text: rgba(146, 64, 14, 1.0),
            }
        }
    }
}

fn read_hkcu_dword(subkey: PCWSTR, value_name: PCWSTR) -> Option<u32> {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut data: u32 = 0;
        let mut cb = size_of::<u32>() as u32;
        let ok = RegQueryValueExW(
            hkey,
            value_name,
            None,
            None,
            Some((&mut data as *mut u32).cast::<u8>()),
            Some(&mut cb),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        ok.then_some(data)
    }
}

fn resolve_base_color_and_darkness(theme_mode: &str) -> ((u8, u8, u8), bool) {
    const LIGHT_NEUTRAL: (u8, u8, u8) = (245, 246, 248);
    const DARK_NEUTRAL: (u8, u8, u8) = (30, 32, 36);

    match theme_mode {
        "Light" => (LIGHT_NEUTRAL, false),
        "Dark" => (DARK_NEUTRAL, true),
        _ => {
            let personalize =
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
            let sys_light = read_hkcu_dword(personalize, w!("SystemUsesLightTheme")) == Some(1);
            let color_prev = read_hkcu_dword(personalize, w!("ColorPrevalence")) == Some(1);
            let neutral = if sys_light { LIGHT_NEUTRAL } else { DARK_NEUTRAL };

            if color_prev
                && let Some(dwm_col) = read_hkcu_dword(
                    w!("Software\\Microsoft\\Windows\\DWM"),
                    w!("ColorizationColor"),
                )
            {
                let r = ((dwm_col >> 16) & 0xFF) as u8;
                let g = ((dwm_col >> 8) & 0xFF) as u8;
                let b = (dwm_col & 0xFF) as u8;
                let tinted = blend_mica_tint(neutral, (r, g, b), 0.08);
                return (tinted, !sys_light);
            }

            (neutral, !sys_light)
        }
    }
}

const RUN_SUBKEY: PCWSTR = w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE_NAME: PCWSTR = w!("WinKit");

/// 读取当前是否启用开机自启（校验非空白且指向当前可执行文件路径，对齐 C# `AutoStartHelper.IsAutoStartEnabled`）。
pub fn is_auto_start_enabled() -> bool {
    let Some(existing) = read_auto_start_value() else {
        return false;
    };
    let clean = existing.trim().trim_matches('"').trim();
    if clean.is_empty() {
        return false;
    }
    match std::env::current_exe() {
        Ok(exe_path) => clean.eq_ignore_ascii_case(&exe_path.to_string_lossy()),
        Err(_) => true,
    }
}

/// 读取当前注册表自启值字符串。
pub fn read_auto_start_value() -> Option<String> {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, Some(0), KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut cb: u32 = 0;
        let query_len = RegQueryValueExW(hkey, RUN_VALUE_NAME, None, None, None, Some(&mut cb));
        if query_len.is_err() || cb == 0 {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u8; cb as usize];
        let ok = RegQueryValueExW(
            hkey,
            RUN_VALUE_NAME,
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut cb),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !ok {
            return None;
        }
        let words: Vec<u16> = buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&w| w != 0)
            .collect();
        Some(String::from_utf16_lossy(&words))
    }
}

/// 开启或关闭开机自启（写入 `"\"{exePath}\""` 或删除键 `"WinKit"`）。
pub fn set_auto_start(enabled: bool) -> bool {
    let exe_path = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return false,
    };
    set_auto_start_for_path(enabled, &exe_path)
}

/// 为指定路径设置开机自启键。
pub fn set_auto_start_for_path(enabled: bool, exe_path: &Path) -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let ok = if enabled {
            let quoted = format!("\"{}\"", exe_path.display());
            let wide = encode_str_wide_nul(&quoted);
            let bytes =
                std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * size_of::<u16>());
            RegSetValueExW(hkey, RUN_VALUE_NAME, Some(0), REG_SZ, Some(bytes)).is_ok()
        } else {
            let _ = RegDeleteValueW(hkey, RUN_VALUE_NAME);
            true
        };
        let _ = RegCloseKey(hkey);
        ok
    }
}

/// 启动时若已开启开机自启（非空白值）且可执行路径发生移动，自动同步更新注册表路径。
pub fn check_and_sync_auto_start_path() {
    let Some(existing) = read_auto_start_value() else {
        return;
    };
    let clean = existing.trim().trim_matches('"').trim();
    if clean.is_empty() {
        return;
    }
    if let Ok(exe_path) = std::env::current_exe() {
        let expected_raw = exe_path.to_string_lossy();
        let expected_quoted = format!("\"{expected_raw}\"");
        if !existing.trim().eq_ignore_ascii_case(&expected_quoted) {
            let _ = set_auto_start_for_path(true, &exe_path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_bg_alpha_follows_translucent_curve() {
        assert!((compute_window_bg_alpha(100) - 240.0 / 255.0).abs() < 1e-5);
        assert!((compute_window_bg_alpha(80) - 192.0 / 255.0).abs() < 1e-5);
        assert!((compute_window_bg_alpha(40) - 96.0 / 255.0).abs() < 1e-5);
        assert!((compute_window_bg_alpha(10) - 96.0 / 255.0).abs() < 1e-5);
    }

    #[test]
    fn mica_tint_keeps_neutral_darkness_and_subtle_saturation() {
        let dark_red = blend_mica_tint((30, 32, 36), (235, 30, 30), 0.08);
        assert!(dark_red.0 > 30 && dark_red.0 < 52);
        assert!(dark_red.1 < 40 && dark_red.2 < 40);

        let light_blue = blend_mica_tint((245, 246, 248), (0, 103, 192), 0.08);
        assert!(light_blue.0 > 220 && light_blue.1 > 230 && light_blue.2 > 235);
    }
}
