//! Win32 窗口层级、桌面驻留（`Progman`）、`Win+D` 免疫、跨进程穿透、遮挡探测、
//! 多屏拓扑查询与 Explorer 重命名检测适配器。

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, MonitorFromWindow,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForSystem, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, FindWindowW, GA_ROOT, GUITHREADINFO, GW_OWNER, GWL_EXSTYLE, GWLP_HWNDPARENT,
    GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST,
    IsWindowVisible, SET_WINDOW_POS_FLAGS, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    WindowFromPoint, WS_EX_LAYERED, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, w};

use crate::domain::window_layout::{LayerState, RectDip, RectPx};

/// 将任意 `OsStr` 无损编码为以 `0` 结尾的 UTF-16 宽字符缓冲区（用于 Win32 `*W` 文件路径接口）。
pub fn encode_wide_nul(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// 将 `&str` 编码为以 `0` 结尾的 UTF-16 宽字符缓冲区。
pub fn encode_str_wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

type StepRecorderFn = fn(&str, &str);
static STEP_RECORDER: OnceLock<StepRecorderFn> = OnceLock::new();

/// 注册进程级脱敏业务轨迹记录函数（由入口 `main.rs` 启动期注册一次）。
pub fn register_step_recorder(recorder: StepRecorderFn) {
    let _ = STEP_RECORDER.set(recorder);
}

/// 记录一条脱敏运行轨迹（严禁传入用户剪贴板/待办/短语正文，仅记录模块与动作状态）。
pub fn record_step(module: &str, action: &str) {
    if let Some(f) = STEP_RECORDER.get() {
        f(module, action);
    }
}

/// 获取全局系统主屏 DPI 缩放比（虚拟桌面 DIP 坐标原点换算统一基准，防止异构多屏重启漂移）。
pub fn primary_dpi_scale() -> f64 {
    (unsafe { GetDpiForSystem().max(96) } as f64) / 96.0
}

/// 返回当前本地时间标准 ISO-8601 字符串（带本地时区偏移，如 `2026-11-27T11:30:00.123+08:00`）。
pub fn now_iso8601_local() -> String {
    unsafe {
        let st = GetLocalTime();
        let mut tzi = TIME_ZONE_INFORMATION::default();
        let mode = GetTimeZoneInformation(&mut tzi);
        let bias_min = match mode {
            2 => tzi.Bias + tzi.DaylightBias, // TIME_ZONE_ID_DAYLIGHT
            1 => tzi.Bias + tzi.StandardBias, // TIME_ZONE_ID_STANDARD
            _ => tzi.Bias,
        };
        // Windows Bias 符号为 UTC - Local，ISO-8601 偏移为 Local - UTC
        let offset_min = -bias_min;
        let sign = if offset_min >= 0 { '+' } else { '-' };
        let abs_min = offset_min.abs();
        let oh = abs_min / 60;
        let om = abs_min % 60;
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}{}{:02}:{:02}",
            st.wYear,
            st.wMonth,
            st.wDay,
            st.wHour,
            st.wMinute,
            st.wSecond,
            st.wMilliseconds,
            sign,
            oh,
            om
        )
    }
}

/// 当前 UTC Unix 秒数。
pub fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 零堆分配检测窗口类名是否等于指定 ASCII 类名（忽略大小写，适用于钩子热路径）。
fn class_name_eq_ascii_ignore_case(hwnd: HWND, expected: &[u8]) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 || len as usize != expected.len() {
        return false;
    }
    buf[..len as usize]
        .iter()
        .zip(expected.iter())
        .all(|(&wch, &exp)| wch < 128 && (wch as u8).eq_ignore_ascii_case(&exp))
}

/// 将待办主窗口 Owner 挂载至系统桌面宿主 `Progman`（实现 `Win+D` 桌面免疫）。
pub fn bind_owner_to_progman(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        if let Ok(progman) = FindWindowW(w!("Progman"), None)
            && !progman.is_invalid()
        {
            SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, progman.0 as isize);
        }
    }
}

/// 解除待办主窗口的 `Progman` 宿主绑定（置顶前必需，否则 Owned Window 会被锁在非置顶带）。
pub fn unbind_owner(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, 0);
    }
}

/// 在 `RefCell` 无借用环境下同步待办窗口的置顶与跨进程穿透层级。
pub fn sync_todo_layer_outside_borrow(
    hwnd: HWND,
    layer: LayerState,
    header_lifted: bool,
    force_above_desktop: bool,
    activate: bool,
) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let effective_pass = layer.is_pass_through() && !header_lifted;
        let cur_ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as usize;
        let base_ex = (cur_ex | (WS_EX_NOREDIRECTIONBITMAP.0 as usize) | (WS_EX_TOOLWINDOW.0 as usize))
            & !(WS_EX_LAYERED.0 as usize)
            & !(WS_EX_TRANSPARENT.0 as usize);
        let want_ex = if effective_pass {
            base_ex | (WS_EX_LAYERED.0 as usize) | (WS_EX_TRANSPARENT.0 as usize)
        } else {
            base_ex
        };
        if want_ex != cur_ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, want_ex as isize);
        }

        let flags = SWP_NOSIZE
            | SWP_NOMOVE
            | SWP_FRAMECHANGED
            | if activate {
                SET_WINDOW_POS_FLAGS(0)
            } else {
                SWP_NOACTIVATE
            };

        if layer.is_pinned() {
            unbind_owner(hwnd);
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        } else if force_above_desktop {
            unbind_owner(hwnd);
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags | SWP_SHOWWINDOW);
            let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags | SWP_SHOWWINDOW);
            bind_owner_to_progman(hwnd);
        } else {
            let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
            bind_owner_to_progman(hwnd);
        }
    }
}

/// 双阶段 Z-Order 刷新，确保待办窗口在 `Win+D` 后跃居桌面图标层之上。
pub fn ensure_window_above_desktop(hwnd: HWND, is_pinned: bool) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let flags = SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
        if is_pinned {
            unbind_owner(hwnd);
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        } else {
            unbind_owner(hwnd);
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
            bind_owner_to_progman(hwnd);
        }
    }
}

/// 物理遮挡探测算法（对齐 `Todo/MainWindow.xaml.cs:L586-L613`）。
pub fn is_window_uncovered(
    hwnd: HWND,
    is_visible: bool,
    is_pass_through: bool,
    active_edit_hwnd: Option<HWND>,
) -> bool {
    if !is_visible || hwnd.0.is_null() {
        return false;
    }
    if is_pass_through {
        return true;
    }
    unsafe {
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_err() {
            return false;
        }
        let center = POINT {
            x: (rc.left + rc.right) / 2,
            y: (rc.top + rc.bottom) / 2,
        };
        let hit = WindowFromPoint(center);
        let hit_root = if hit.0.is_null() {
            HWND::default()
        } else {
            GetAncestor(hit, GA_ROOT)
        };
        let fg = GetForegroundWindow();

        if hit_root == hwnd || fg == hwnd {
            return true;
        }
        if let Some(edit_h) = active_edit_hwnd
            && !edit_h.0.is_null()
            && (hit_root == edit_h || fg == edit_h)
        {
            return true;
        }
        false
    }
}

/// 穿透前台锁定强制激活目标窗口（`AttachThreadInput` + `SetForegroundWindow`）。
pub fn force_set_foreground_window(target: HWND) -> bool {
    if target.0.is_null() {
        return false;
    }
    unsafe {
        let fg = GetForegroundWindow();
        if fg == target {
            return true;
        }
        let fg_tid = if fg.0.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let cur_tid = GetCurrentThreadId();
        let attached = fg_tid != 0
            && fg_tid != cur_tid
            && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let ok = SetForegroundWindow(target).as_bool();
        if attached {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
        ok
    }
}

/// 检测鼠标指针是否位于窗口顶部感应带（`44 DIP` 高，用于穿透态自动解禁标题栏）。
pub fn is_cursor_in_header_band(hwnd: HWND, header_h_dip: f32, scale: f32) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe {
        let mut pt = POINT::default();
        let mut rc = RECT::default();
        if GetCursorPos(&mut pt).is_err() || GetWindowRect(hwnd, &mut rc).is_err() {
            return false;
        }
        let band_h = ((header_h_dip + 4.0) * scale).round() as i32;
        pt.x >= rc.left && pt.x <= rc.right && pt.y >= rc.top && pt.y <= rc.top + band_h
    }
}

/// 枚举所有活动显示器的工作区（物理像素）。
pub fn enum_monitor_work_areas_px() -> Vec<RectPx> {
    unsafe extern "system" fn cb(
        hmon: HMONITOR,
        _hdc: HDC,
        _rc: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let list = unsafe { &mut *(lparam.0 as *mut Vec<RectPx>) };
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(hmon, &mut mi).as_bool() } {
            let r = mi.rcWork;
            list.push(RectPx::new(r.left, r.top, r.right, r.bottom));
        }
        BOOL(1)
    }

    let mut out: Vec<RectPx> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(cb),
            LPARAM((&mut out as *mut Vec<RectPx>) as isize),
        );
    }
    out
}

/// 枚举所有活动显示器的工作区（统一按主屏系统缩放比映射至虚拟桌面 DIP 坐标系，杜绝异构多屏原点重叠错位）。
pub fn enum_monitor_work_areas_dip() -> Vec<RectDip> {
    let s = primary_dpi_scale();
    enum_monitor_work_areas_px()
        .into_iter()
        .map(|r| {
            RectDip::new(
                r.left as f64 / s,
                r.top as f64 / s,
                r.width() as f64 / s,
                r.height() as f64 / s,
            )
        })
        .collect()
}

/// 获取主显示器工作区（逻辑 DIP，与 [`enum_monitor_work_areas_dip`] 同一坐标系）。
pub fn primary_work_area_dip() -> RectDip {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let (r, _) = monitor_info_px_and_scale(hmon);
        let s = primary_dpi_scale();
        RectDip::new(
            r.left as f64 / s,
            r.top as f64 / s,
            r.width() as f64 / s,
            r.height() as f64 / s,
        )
    }
}

/// 计算全部显示器联合虚拟屏边界（逻辑 DIP）。
pub fn virtual_screen_dip(monitors: &[RectDip]) -> RectDip {
    if monitors.is_empty() {
        return primary_work_area_dip();
    }
    let mut left = f64::INFINITY;
    let mut top = f64::INFINITY;
    let mut right = f64::NEG_INFINITY;
    let mut bottom = f64::NEG_INFINITY;
    for m in monitors {
        left = left.min(m.left);
        top = top.min(m.top);
        right = right.max(m.right());
        bottom = bottom.max(m.bottom());
    }
    RectDip::new(left, top, (right - left).max(1.0), (bottom - top).max(1.0))
}

/// 获取物理点所在显示器工作区及 DPI 缩放比。
pub fn monitor_work_area_for_point_px(pt: POINT) -> (RectPx, f32) {
    unsafe {
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        monitor_info_px_and_scale(hmon)
    }
}

/// 获取窗口所在显示器工作区及 DPI 缩放比。
pub fn monitor_work_area_for_hwnd_px(hwnd: HWND) -> (RectPx, f32) {
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        monitor_info_px_and_scale(hmon)
    }
}

unsafe fn monitor_info_px_and_scale(hmon: HMONITOR) -> (RectPx, f32) {
    unsafe {
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(hmon, &mut mi);
        let mut dx = 96u32;
        let mut dy = 96u32;
        let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let r = mi.rcWork;
        (
            RectPx::new(r.left, r.top, r.right, r.bottom),
            (dx.max(96) as f32) / 96.0,
        )
    }
}

/// 检测前台窗口是否正处于 Explorer / 桌面文件重命名态（4 类白名单 + `Edit` 焦点检测，全栈零堆分配）。
pub fn is_explorer_renaming(fg_hwnd: HWND) -> bool {
    if fg_hwnd.0.is_null() {
        return false;
    }
    let is_explorer = class_name_eq_ascii_ignore_case(fg_hwnd, b"CabinetWClass")
        || class_name_eq_ascii_ignore_case(fg_hwnd, b"ExploreWClass")
        || class_name_eq_ascii_ignore_case(fg_hwnd, b"Progman")
        || class_name_eq_ascii_ignore_case(fg_hwnd, b"WorkerW");
    if !is_explorer {
        return false;
    }

    unsafe {
        let tid = GetWindowThreadProcessId(fg_hwnd, None);
        let mut gti = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if tid != 0
            && GetGUIThreadInfo(tid, &mut gti).is_ok()
            && !gti.hwndFocus.0.is_null()
            && class_name_eq_ascii_ignore_case(gti.hwndFocus, b"Edit")
        {
            return true;
        }
        // Win11 多标签 Explorer 跨线程子窗口回退：查全局活动线程
        let mut global_gti = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(0, &mut global_gti).is_ok()
            && !global_gti.hwndFocus.0.is_null()
            && class_name_eq_ascii_ignore_case(global_gti.hwndFocus, b"Edit")
        {
            return true;
        }
    }
    false
}

/// 获取目标窗口插入符屏幕物理坐标 `(x, y + 4)`，不可用时回退至鼠标指针坐标 `(x, y)` 并返回 `used_caret`。
pub fn get_caret_anchor_or_mouse(target_hwnd: HWND) -> (POINT, bool) {
    unsafe {
        if !target_hwnd.0.is_null() {
            let tid = GetWindowThreadProcessId(target_hwnd, None);
            if tid != 0 {
                let mut gti = GUITHREADINFO {
                    cbSize: size_of::<GUITHREADINFO>() as u32,
                    ..Default::default()
                };
                if GetGUIThreadInfo(tid, &mut gti).is_ok() && !gti.hwndCaret.0.is_null() {
                    let mut pt = POINT {
                        x: gti.rcCaret.left,
                        y: gti.rcCaret.bottom,
                    };
                    if ClientToScreen(gti.hwndCaret, &mut pt).as_bool() && (pt.x != 0 || pt.y != 0)
                    {
                        return (POINT { x: pt.x, y: pt.y + 4 }, true);
                    }
                }
            }
        }
        let mut mouse = POINT::default();
        let _ = GetCursorPos(&mut mouse);
        (mouse, false)
    }
}

/// 判断物理屏幕点是否落在当前可见附属弹窗（如剪贴板/常用短语及其同线程最多 6 层 `GW_OWNER` 附属窗口）内部。
///
/// 全程使用纯内核 `EnumThreadWindows` 遍历本线程窗口，绝不调用跨进程 `WindowFromPoint`，零卡死摘钩风险。
pub fn is_point_in_auxiliary_popup(pt: POINT, aux_roots: &[HWND]) -> bool {
    struct EnumCtx<'a> {
        pt: POINT,
        aux_roots: &'a [HWND],
        matched: bool,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx<'_>) };
        if !unsafe { IsWindowVisible(hwnd).as_bool() } {
            return BOOL(1);
        }
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rc).is_err() } {
            return BOOL(1);
        }
        if !(ctx.pt.x >= rc.left
            && ctx.pt.x <= rc.right
            && ctx.pt.y >= rc.top
            && ctx.pt.y <= rc.bottom)
        {
            return BOOL(1);
        }

        // 检查窗口本身或其最多 6 层 GW_OWNER 祖先是否归属于任一可见辅助浮窗
        let mut cur = hwnd;
        for _ in 0..6 {
            if cur.0.is_null() {
                break;
            }
            if ctx.aux_roots.contains(&cur) && unsafe { IsWindowVisible(cur).as_bool() } {
                ctx.matched = true;
                return BOOL(0); // 找到即终止枚举
            }
            match unsafe { GetWindow(cur, GW_OWNER) } {
                Ok(owner) if !owner.0.is_null() => cur = owner,
                _ => break,
            }
        }
        BOOL(1)
    }

    if aux_roots.is_empty() {
        return false;
    }

    // 快速路径：直接命中任一可见辅助根窗口
    unsafe {
        for &root in aux_roots {
            if root.0.is_null() || !IsWindowVisible(root).as_bool() {
                continue;
            }
            let mut rc = RECT::default();
            if GetWindowRect(root, &mut rc).is_ok()
                && pt.x >= rc.left
                && pt.x <= rc.right
                && pt.y >= rc.top
                && pt.y <= rc.bottom
            {
                return true;
            }
        }

        let mut ctx = EnumCtx {
            pt,
            aux_roots,
            matched: false,
        };
        let _ = EnumThreadWindows(
            GetCurrentThreadId(),
            Some(enum_cb),
            LPARAM((&mut ctx as *mut EnumCtx<'_>) as isize),
        );
        ctx.matched
    }
}
