use std::ffi::c_void;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};

/// 为无边框 DComp 窗口应用纯半透明配置与 Win11 原生硬件圆角（Win10 由 DComp `IDCompositionRectangleClip` 兜底圆角）。
///
/// 窗口真实透明度完全由 DirectComposition 预乘 Alpha 表面上的 `ThemePalette::window_bg` 控制，
/// 不叠加系统 Acrylic / Mica 模糊层，避免低透明度发雾或 100% 档位不实。
///
/// 铁律：**严禁在持有 `RefCell` 借用期间调用**（`DwmSetWindowAttribute` 可能同步触发窗口重入消息）。
pub fn apply_window_backdrop(hwnd: HWND, is_dark: bool) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let dark_flag: i32 = if is_dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_flag as *const i32).cast::<c_void>(),
            size_of::<i32>() as u32,
        );

        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            std::ptr::from_ref(&corner).cast::<c_void>(),
            size_of_val(&corner) as u32,
        );
    }
}
