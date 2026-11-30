//! 跨 9 窗复用的轻量 Win32 窗口外壳基础设施（收口类注册、安全 `WM_PAINT`、DPI 同步、缩放会话、拖拽回弹与原生对话框）。

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ValidateRect;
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

use crate::domain::window_layout::{RectPx, clamp_drag_bounds};
use crate::platform::win_layer::{
    encode_str_wide_nul, enum_monitor_work_areas_px, monitor_work_area_for_hwnd_px,
    monitor_work_area_for_point_px,
};

/// 注册标准无边框自绘窗口类（支持可选 `CS_DBLCLKS`）。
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

/// 标准 DComp `WM_PAINT` 包装：先 `ValidateRect` 清空本次更新区再执行绘制并直接返回 `0`，
/// 绝不调用 `DefWindowProcW`，杜绝系统清除设备重建后标记的补绘脏区。
pub fn paint_window(hwnd: HWND, render_fn: impl FnOnce()) -> LRESULT {
    unsafe {
        let _ = ValidateRect(Some(hwnd), None);
    }
    render_fn();
    LRESULT(0)
}

/// 开启一次 `WM_MOUSELEAVE` 悬停离开追踪。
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

/// 建窗后检测实际所在屏幕 DPI，若与创建期估算 DPI 不同则立即同步窗口物理尺寸（修复异构多屏尺寸失配）。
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

/// 计算主显示器工作区居中物理矩形 `(x, y, phys_w, phys_h, dpi)`。
pub fn center_rect_on_primary_px(width_dip: f32, height_dip: f32) -> (i32, i32, i32, i32, u32) {
    let (work, scale) = monitor_work_area_for_point_px(POINT { x: 0, y: 0 });
    let dpi = (scale * 96.0).round().max(96.0) as u32;
    let pw = (width_dip * scale).round().max(1.0) as i32;
    let ph = (height_dip * scale).round().max(1.0) as i32;
    let x = work.left + (work.width() - pw) / 2;
    let y = work.top + (work.height() - ph) / 2;
    (x, y, pw, ph, dpi)
}

/// 对任意窗口执行跨屏边界约束回弹（左/右留 1/5 宽、顶边 100% 严禁越界、底边留 2/5 高）。
pub fn clamp_window_to_monitors(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let mut rect = RECT::default();
        let mut cursor = POINT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() || GetCursorPos(&mut cursor).is_err() {
            return;
        }
        let monitors = enum_monitor_work_areas_px();
        if monitors.is_empty() {
            return;
        }
        let (cur_area, _) = monitor_work_area_for_point_px(cursor);
        let win_rect = RectPx::new(rect.left, rect.top, rect.right, rect.bottom);
        let (nx, ny) = clamp_drag_bounds(win_rect, cur_area, &monitors);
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

/// 启动原生标题栏拖拽并在松手后自动执行跨屏越界回弹（必须在释放所有 `RefCell` 借用后调用）。
pub fn begin_caption_drag_and_clamp(hwnd: HWND) {
    unsafe {
        let _ = ReleaseCapture();
        let _ = SendMessageW(
            hwnd,
            WM_NCLBUTTONDOWN,
            Some(WPARAM(HTCAPTION as usize)),
            Some(LPARAM(0)),
        );
    }
    clamp_window_to_monitors(hwnd);
}

/// 统一处理 `WM_DPICHANGED`：同步窗口物理矩形并返回 `(new_dpi, new_w_dip, new_h_dip)`。
///
/// 若 `fixed_size_dip` 为 `Some((w, h))`，按固定逻辑宽高换算；否则采用系统建议矩形。
pub fn apply_wm_dpichanged(
    hwnd: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
    fixed_size_dip: Option<(f32, f32)>,
) -> Option<(u32, f32, f32)> {
    let new_dpi = ((wparam.0 & 0xFFFF) as u32).max(96);
    if lparam.0 == 0 {
        return None;
    }
    let suggested = unsafe { *(lparam.0 as *const RECT) };
    let scale = new_dpi as f32 / 96.0;
    let (pw, ph, w_dip, h_dip) = if let Some((fw, fh)) = fixed_size_dip {
        let pw = (fw * scale).round().max(1.0) as i32;
        let ph = (fh * scale).round().max(1.0) as i32;
        (pw, ph, fw, fh)
    } else {
        let pw = (suggested.right - suggested.left).max(1);
        let ph = (suggested.bottom - suggested.top).max(1);
        (pw, ph, pw as f32 / scale, ph as f32 / scale)
    };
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
    Some((new_dpi, w_dip, h_dip))
}

/// 通用右下角缩放会话状态机（消除 3 个可缩放窗口的重复字段与逻辑，配合 `WM_CAPTURECHANGED` 防卡死）。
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

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// 记录缩放起点（调用方在释放 `RefCell` 借用后执行 `SetCapture(hwnd)`）。
    pub fn begin(&mut self, width_dip: f32, height_dip: f32) {
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        self.active = true;
        self.start_pt = pt;
        self.start_size_dip = (width_dip, height_dip);
    }

    /// 根据当前鼠标物理位置与所在屏工作区边界计算钳制后的目标 `(new_w_dip, new_h_dip, phys_w, phys_h)`。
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

    /// 结束或取消缩放会话；返回之前是否处于活跃缩放态。
    pub fn finish(&mut self) -> bool {
        let was = self.active;
        self.active = false;
        was
    }
}

/// 在借用外启动窗口鼠标捕获。
pub fn set_window_capture(hwnd: HWND) {
    unsafe {
        let _ = SetCapture(hwnd);
    }
}

/// 在借用外释放窗口鼠标捕获。
pub fn release_window_capture() {
    unsafe {
        let _ = ReleaseCapture();
    }
}

/// 弹出非归属系统警告提示框（仅用于数据/配置读熔断可见保护，严禁在持锁或 `RefCell` 借用期内调用）。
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

/// 弹出原生“是/否”二次确认框（严禁在持锁或 `RefCell` 借用期内调用）。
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

/// 主调度窗接收只读熔断告警通知的应用消息（零借用弹出系统可见警告）。
pub const WM_APP_STORAGE_FAULT: u32 = WM_APP + 120;

static FAULT_DISPATCH_HWND: AtomicIsize = AtomicIsize::new(0);
static PENDING_STORAGE_FAULTS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// 注册接收存储读熔断告警的主调度窗口句柄。
pub fn register_fault_alert_hwnd(hwnd: HWND) {
    FAULT_DISPATCH_HWND.store(hwnd.0 as isize, Ordering::Release);
}

/// 异步投递只读熔断文件名至主调度窗（允许任意窗口或惰性加载点安全调用，绝不阻塞或触发借用重入）。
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

/// 取出当前排队的全部待告警只读熔断文件名列表。
pub fn take_pending_storage_faults() -> Vec<&'static str> {
    PENDING_STORAGE_FAULTS
        .lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default()
}
