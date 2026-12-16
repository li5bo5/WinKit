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
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForSystem, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, EnumWindows, FindWindowExW, FindWindowW, GA_ROOT, GUITHREADINFO,
    GW_HWNDPREV, GW_OWNER, GWL_EXSTYLE, GetAncestor, GetClassNameW, GetCursorPos,
    GetForegroundWindow, GetGUIThreadInfo, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST, IsHungAppWindow, IsWindow,
    IsWindowVisible, SET_WINDOW_POS_FLAGS, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    WindowFromPoint, WS_EX_LAYERED, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, w};

use crate::domain::window_layout::{LayerState, RectDip, RectPx};

pub fn encode_wide_nul(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

pub fn encode_str_wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

type StepRecorderFn = fn(&str, &str);
static STEP_RECORDER: OnceLock<StepRecorderFn> = OnceLock::new();

pub fn register_step_recorder(recorder: StepRecorderFn) {
    let _ = STEP_RECORDER.set(recorder);
}

// 隐私红线：严禁传入用户剪贴板/待办/短语正文，仅记录脱敏动作
pub fn record_step(module: &str, action: &str) {
    if let Some(f) = STEP_RECORDER.get() {
        f(module, action);
    }
}

// 虚拟桌面 DIP 坐标统一按主屏缩放比换算，避免异构多屏原点错位与重启漂移
pub fn primary_dpi_scale() -> f64 {
    (unsafe { GetDpiForSystem().max(96) } as f64) / 96.0
}

pub fn now_iso8601_local() -> String {
    let st = unsafe { GetLocalTime() };
    let offset_min = (crate::domain::model::local_utc_offset_secs() / 60) as i32;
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

pub fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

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

pub fn is_desktop_class_window(hwnd: HWND) -> bool {
    class_name_eq_ascii_ignore_case(hwnd, b"Progman")
        || class_name_eq_ascii_ignore_case(hwnd, b"WorkerW")
}

// Win11 24H2 的 SHELLDLL_DefView 位于 Progman 下，Win10/23H2 位于顶层 WorkerW 下
fn find_desktop_host_window() -> Option<HWND> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), None).ok().filter(|h| !h.is_invalid());
        if let Some(pm) = progman
            && let Ok(def_view) = FindWindowExW(Some(pm), None, w!("SHELLDLL_DefView"), None)
            && !def_view.0.is_null()
        {
            return Some(pm);
        }

        unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            if let Ok(def_view) =
                unsafe { FindWindowExW(Some(hwnd), None, w!("SHELLDLL_DefView"), None) }
                && !def_view.0.is_null()
            {
                let out = unsafe { &mut *(lparam.0 as *mut Option<HWND>) };
                *out = Some(hwnd);
                return BOOL(0);
            }
            BOOL(1)
        }

        let mut found: Option<HWND> = None;
        let _ = EnumWindows(
            Some(enum_cb),
            LPARAM((&mut found as *mut Option<HWND>) as isize),
        );
        found.or(progman)
    }
}

fn is_desktop_above_window(hwnd: HWND) -> Option<HWND> {
    if hwnd.0.is_null() {
        return None;
    }
    let desktop = find_desktop_host_window()?;
    if desktop == hwnd {
        return None;
    }
    unsafe {
        let mut cur = hwnd;
        for _ in 0..512 {
            let Ok(prev) = GetWindow(cur, GW_HWNDPREV) else {
                break;
            };
            if prev.0.is_null() {
                break;
            }
            if prev == desktop {
                return Some(desktop);
            }
            cur = prev;
        }
    }
    None
}

fn place_window_directly_above_desktop(hwnd: HWND, desktop: HWND) {
    unsafe {
        let flags = SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
        if let Ok(prev) = GetWindow(desktop, GW_HWNDPREV)
            && !prev.0.is_null()
        {
            if prev == hwnd {
                let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, flags | SWP_NOZORDER);
                return;
            }
            let prev_ex = GetWindowLongPtrW(prev, GWL_EXSTYLE) as u32;
            if (prev_ex & WS_EX_TOPMOST.0) == 0 {
                let _ = SetWindowPos(hwnd, Some(prev), 0, 0, 0, 0, flags);
                return;
            }
        }
        // 桌面已位于非置顶层最顶部（Win+D 态）：通过 TOPMOST -> NOTOPMOST 落位其正上方
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
    }
}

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
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        } else if force_above_desktop {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags | SWP_SHOWWINDOW);
            let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags | SWP_SHOWWINDOW);
        } else {
            let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
        }
    }
}

pub fn ensure_window_above_desktop_if_covered(hwnd: HWND, is_pinned: bool) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    if is_pinned {
        unsafe {
            let flags = SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        }
        return true;
    }
    if let Some(desktop) = is_desktop_above_window(hwnd) {
        place_window_directly_above_desktop(hwnd, desktop);
        return true;
    }
    false
}

pub fn ensure_window_above_desktop(hwnd: HWND, is_pinned: bool) {
    if hwnd.0.is_null() {
        return;
    }
    if !ensure_window_above_desktop_if_covered(hwnd, is_pinned) {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
            );
        }
    }
}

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

pub fn force_set_foreground_window(target: HWND) -> bool {
    if target.0.is_null() {
        return false;
    }
    unsafe {
        if IsHungAppWindow(target).as_bool() {
            return false;
        }
        let fg = GetForegroundWindow();
        if fg == target {
            return true;
        }
        if !fg.0.is_null() && IsHungAppWindow(fg).as_bool() {
            return false;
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

pub fn monitor_work_area_for_point_px(pt: POINT) -> (RectPx, f32) {
    unsafe {
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        monitor_info_px_and_scale(hmon)
    }
}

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
                    let rc = gti.rcCaret;
                    if rc.left != 0 || rc.top != 0 || rc.right != 0 || rc.bottom != 0 {
                        let mut pt = POINT {
                            x: rc.left,
                            y: rc.bottom,
                        };
                        if ClientToScreen(gti.hwndCaret, &mut pt).as_bool()
                            && (pt.x != 0 || pt.y != 0)
                        {
                            return (POINT { x: pt.x, y: pt.y + 4 }, true);
                        }
                    }
                }
            }
        }
        let mut mouse = POINT::default();
        let _ = GetCursorPos(&mut mouse);
        (mouse, false)
    }
}

// 仅用 EnumThreadWindows 查本线程窗口，禁止调跨进程 WindowFromPoint 以防阻塞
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

        let mut cur = hwnd;
        for _ in 0..6 {
            if cur.0.is_null() {
                break;
            }
            if ctx.aux_roots.contains(&cur) && unsafe { IsWindowVisible(cur).as_bool() } {
                ctx.matched = true;
                return BOOL(0);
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

pub fn is_external_process_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return false;
    }
    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid != 0 && pid != std::process::id()
}

pub fn is_deactivated_to_external(lparam: LPARAM) -> bool {
    let next = HWND(lparam.0 as *mut std::ffi::c_void);
    if next.0.is_null() {
        return true;
    }
    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(next, Some(&mut pid));
    }
    pid != std::process::id()
}
