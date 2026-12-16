use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ScreenToClient, ValidateRect};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, GetCursorPos, GetWindowRect, HTCAPTION, IDC_ARROW, IDYES, IsWindow, LoadCursorW,
    MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MessageBoxW,
    PostMessageW, RegisterClassW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SendMessageW, SetWindowPos, WM_APP, WM_NCLBUTTONDOWN, WNDCLASSW, WNDPROC,
};
use windows::core::PCWSTR;

use crate::domain::window_layout::{RectPx, snap_window_to_screen_edges};
use crate::platform::win_layer::{
    encode_str_wide_nul, enum_monitor_metrics_px, monitor_work_area_for_hwnd_px,
    monitor_work_area_for_point_px,
};

#[inline]
pub fn lparam_point_px(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

#[inline]
pub fn lparam_point_dip(lparam: LPARAM, dpi: u32) -> (f32, f32) {
    let (x, y) = lparam_point_px(lparam);
    let scale = dpi.max(96) as f32 / 96.0;
    (x as f32 / scale, y as f32 / scale)
}

pub fn register_window_class(class_name: PCWSTR, wnd_proc: WNDPROC, double_clicks: bool) {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            style: if double_clicks {
                CS_DBLCLKS
            } else {
                Default::default()
            },
            lpfnWndProc: wnd_proc,
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);
    }
}

// 必须先 ValidateRect 再绘制且不调 DefWindowProcW，防止清除设备重建后标记的补绘脏区
pub fn paint_window(hwnd: HWND, render_fn: impl FnOnce()) -> LRESULT {
    unsafe {
        let _ = ValidateRect(Some(hwnd), None);
    }
    render_fn();
    LRESULT(0)
}

pub fn track_mouse_leave(hwnd: HWND) {
    unsafe {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        let _ = TrackMouseEvent(&mut tme);
    }
}

pub fn sync_window_dpi_size(hwnd: HWND, width_dip: f32, height_dip: f32, init_dpi: u32) -> u32 {
    let actual_dpi = unsafe { GetDpiForWindow(hwnd).max(96) };
    if actual_dpi != init_dpi {
        let scale = actual_dpi as f32 / 96.0;
        let pw = (width_dip * scale).round().max(1.0) as i32;
        let ph = (height_dip * scale).round().max(1.0) as i32;
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                pw,
                ph,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
    actual_dpi
}

pub fn center_rect_on_primary_px(width_dip: f32, height_dip: f32) -> (i32, i32, i32, i32, u32) {
    let (work, scale) = monitor_work_area_for_point_px(POINT { x: 0, y: 0 });
    let dpi = (scale * 96.0).round().max(96.0) as u32;
    let pw = (width_dip * scale).round().max(1.0) as i32;
    let ph = (height_dip * scale).round().max(1.0) as i32;
    let x = work.left + (work.width() - pw) / 2;
    let y = work.top + (work.height() - ph) / 2;
    (x, y, pw, ph, dpi)
}

fn snap_window_to_monitors(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return;
        }
        let monitors = enum_monitor_metrics_px();
        if monitors.is_empty() {
            return;
        }
        let win_rect = RectPx::new(rect.left, rect.top, rect.right, rect.bottom);
        let (nx, ny) = snap_window_to_screen_edges(win_rect, &monitors);
        if nx != rect.left || ny != rect.top {
            let _ = SetWindowPos(
                hwnd,
                None,
                nx,
                ny,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

// 内含同步消息循环，必须在释放所有 RefCell 借用后调用；仅在窗口发生实际位移时执行边缘吸附
pub fn begin_caption_drag_and_clamp_moved(hwnd: HWND) -> bool {
    let mut before = RECT::default();
    let had_before = unsafe { GetWindowRect(hwnd, &mut before).is_ok() };
    unsafe {
        let _ = ReleaseCapture();
        let _ = SendMessageW(
            hwnd,
            WM_NCLBUTTONDOWN,
            Some(WPARAM(HTCAPTION as usize)),
            Some(LPARAM(0)),
        );
    }
    let mut after = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut after).is_err() } {
        return false;
    }
    if had_before && before.left == after.left && before.top == after.top {
        return false;
    }
    snap_window_to_monitors(hwnd);
    !had_before
        || unsafe {
            GetWindowRect(hwnd, &mut after).is_ok()
                && (before.left != after.left || before.top != after.top)
        }
}

pub fn begin_caption_drag_and_clamp(hwnd: HWND) {
    let _ = begin_caption_drag_and_clamp_moved(hwnd);
}

pub fn is_screen_point_outside_window(hwnd: HWND, screen_x: i32, screen_y: i32) -> bool {
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rc).is_ok() } {
        !(screen_x >= rc.left
            && screen_x <= rc.right
            && screen_y >= rc.top
            && screen_y <= rc.bottom)
    } else {
        false
    }
}

pub fn cursor_client_dip(hwnd: HWND, dpi: u32) -> Option<(f32, f32)> {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt).is_ok() && ScreenToClient(hwnd, &mut pt).as_bool() } {
        let scale = dpi.max(96) as f32 / 96.0;
        Some((pt.x as f32 / scale, pt.y as f32 / scale))
    } else {
        None
    }
}

pub fn apply_wm_dpichanged(
    hwnd: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
    w_dip: f32,
    h_dip: f32,
) -> Option<(u32, u32, u32)> {
    let new_dpi = ((wparam.0 & 0xFFFF) as u32).max(96);
    if lparam.0 == 0 {
        return None;
    }
    let suggested = unsafe { *(lparam.0 as *const RECT) };
    let scale = new_dpi as f32 / 96.0;
    let pw = (w_dip * scale).round().max(1.0) as i32;
    let ph = (h_dip * scale).round().max(1.0) as i32;
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            suggested.left,
            suggested.top,
            pw,
            ph,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    Some((new_dpi, pw as u32, ph as u32))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ResizeSession {
    active: bool,
    start_pt: POINT,
    start_size_dip: (f32, f32),
}

impl ResizeSession {
    pub const fn new() -> Self {
        Self {
            active: false,
            start_pt: POINT { x: 0, y: 0 },
            start_size_dip: (0.0, 0.0),
        }
    }

    pub fn begin(&mut self, width_dip: f32, height_dip: f32) {
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        self.active = true;
        self.start_pt = pt;
        self.start_size_dip = (width_dip, height_dip);
    }

    pub fn compute_clamped(
        &self,
        hwnd: HWND,
        dpi: u32,
        min_w_dip: f32,
        min_h_dip: f32,
    ) -> Option<(f32, f32, i32, i32)> {
        if !self.active {
            return None;
        }
        let mut cur = POINT::default();
        let mut wr = RECT::default();
        unsafe {
            if GetCursorPos(&mut cur).is_err() || GetWindowRect(hwnd, &mut wr).is_err() {
                return None;
            }
        }
        let scale = dpi.max(96) as f32 / 96.0;
        let dx = (cur.x - self.start_pt.x) as f32 / scale;
        let dy = (cur.y - self.start_pt.y) as f32 / scale;
        let (area, _) = monitor_work_area_for_hwnd_px(hwnd);
        let max_w = ((area.right - wr.left) as f32 / scale).max(min_w_dip);
        let max_h = ((area.bottom - wr.top) as f32 / scale).max(min_h_dip);
        let nw = (self.start_size_dip.0 + dx).clamp(min_w_dip, max_w);
        let nh = (self.start_size_dip.1 + dy).clamp(min_h_dip, max_h);
        let pw = (nw * scale).round().max(1.0) as i32;
        let ph = (nh * scale).round().max(1.0) as i32;
        Some((nw, nh, pw, ph))
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn finish(&mut self) -> bool {
        let was = self.active;
        self.active = false;
        was
    }
}

pub fn set_window_capture(hwnd: HWND) {
    unsafe {
        let _ = SetCapture(hwnd);
    }
}

pub fn release_window_capture() {
    unsafe {
        let _ = ReleaseCapture();
    }
}

pub fn beep_warning() {
    unsafe {
        let _ = MessageBeep(MB_ICONWARNING);
    }
}

// 下方原生模态框均会开启嵌套消息循环，严禁在持锁或 RefCell 借用期内调用
pub fn show_native_warning_box(title: &str, msg: &str) {
    let w_title = encode_str_wide_nul(title);
    let w_msg = encode_str_wide_nul(msg);
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR(w_msg.as_ptr()),
            PCWSTR(w_title.as_ptr()),
            MB_OK | MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST,
        );
    }
}

pub fn confirm_native_yes_no(owner: HWND, title: &str, msg: &str) -> bool {
    let w_title = encode_str_wide_nul(title);
    let w_msg = encode_str_wide_nul(msg);
    let owner_opt = (!owner.0.is_null()).then_some(owner);
    unsafe {
        MessageBoxW(
            owner_opt,
            PCWSTR(w_msg.as_ptr()),
            PCWSTR(w_title.as_ptr()),
            MB_YESNO | MB_ICONQUESTION | MB_SETFOREGROUND | MB_TOPMOST,
        ) == IDYES
    }
}

pub const WM_APP_STORAGE_FAULT: u32 = WM_APP + 120;

static FAULT_DISPATCH_HWND: AtomicIsize = AtomicIsize::new(0);
static PENDING_STORAGE_FAULTS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

pub fn register_fault_alert_hwnd(hwnd: HWND) {
    FAULT_DISPATCH_HWND.store(hwnd.0 as isize, Ordering::Release);
}

pub fn notify_storage_fault(file_label: &'static str) {
    if let Ok(mut q) = PENDING_STORAGE_FAULTS.lock()
        && !q.contains(&file_label)
    {
        q.push(file_label);
    }
    let raw = FAULT_DISPATCH_HWND.load(Ordering::Acquire);
    if raw != 0 {
        let hwnd = HWND(raw as *mut c_void);
        if unsafe { IsWindow(Some(hwnd)).as_bool() } {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_STORAGE_FAULT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

pub fn take_pending_storage_faults() -> Vec<&'static str> {
    PENDING_STORAGE_FAULTS
        .lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default()
}
