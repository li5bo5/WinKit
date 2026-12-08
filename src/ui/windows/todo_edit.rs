//! 新建 / 编辑待办弹窗（固定宽 `240 DIP`，高度随 1~15 行自适应，支持 `WH_MOUSE_LL` 外部双击提交与排除规则）。

use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetDoubleClickTime, SetFocus, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_RETURN,
    VK_RWIN, VK_S, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, GetSystemMetrics,
    GetWindowRect, HHOOK, HWND_NOTOPMOST, HWND_TOPMOST, KillTimer, MSLLHOOKSTRUCT, PostMessageW,
    SM_CXDOUBLECLK, SM_CYDOUBLECLK, SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    SetForegroundWindow, SetTimer, SetWindowPos, SetWindowsHookExW, ShowWindow, UnhookWindowsHookEx,
    WH_MOUSE_LL,
    WM_APP, WM_CAPTURECHANGED, WM_CHAR, WM_DEADCHAR, WM_DESTROY, WM_DPICHANGED, WM_IME_CHAR,
    WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_NOTIFY, WM_IME_REQUEST, WM_IME_SETCONTEXT,
    WM_IME_STARTCOMPOSITION, WM_INPUTLANGCHANGE, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETFOCUS, WM_SYSKEYDOWN, WM_TIMER, WM_UNICHAR,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::domain::text_limit::limit_todo_virtual_length;
use crate::platform::rich_input::{EditKind, WindowlessRichEdit};
use crate::platform::theme_sys::ThemePalette;
use crate::platform::win_layer::{is_point_in_auxiliary_popup, monitor_work_area_for_hwnd_px};
use crate::ui::backdrop::apply_window_backdrop;
use crate::ui::gpu::{ContentTypography, SharedGpu};
use crate::ui::surface::WindowSurface;
use crate::ui::tokens::{H_PAD, RADIUS_WINDOW};
use crate::ui::widgets::{RectF, draw_input_frame, draw_text, draw_window_shell};
use crate::ui::windows::window_shell::{
    begin_caption_drag_and_clamp, paint_window, register_window_class,
};

const EDIT_CLASS: PCWSTR = w!("WinKit_TodoEditDialog_v3");
const OUTER_PAD_X: f32 = H_PAD;
const OUTER_PAD_TOP: f32 = 14.0;
const OUTER_PAD_BOTTOM: f32 = 10.0;
const HEADER_INPUT_GAP: f32 = 8.0;
const HINT_GAP_TOP: f32 = 6.0;
const INPUT_PAD_X: f32 = 10.0;
const INPUT_PAD_Y: f32 = 7.0;
const OWNER_SUPPRESS_AFTER_DBLCLK_MS: u64 = 220;

fn title_h_dip(m: ContentTypography) -> f32 {
    (m.title_font + 6.0).round()
}

fn header_total_h_dip(m: ContentTypography) -> f32 {
    title_h_dip(m) + HEADER_INPUT_GAP
}

fn hint_h_dip(m: ContentTypography) -> f32 {
    (m.meta_center_font + 4.0).round().max(14.0)
}

fn bottom_total_h_dip(m: ContentTypography) -> f32 {
    HINT_GAP_TOP + hint_h_dip(m) + OUTER_PAD_BOTTOM
}

fn min_input_inner_dip(font_dip: f32) -> f32 {
    (font_dip * 1.28).max(16.0)
}

fn max_input_inner_dip(font_dip: f32) -> f32 {
    (font_dip * 24.2).clamp(290.0, 420.0)
}

const WM_APP_EXTERNAL_DBLCLK: u32 = WM_APP + 51;
const TIMER_CARET_BLINK: usize = 9001;

// 全局原子态供 WH_MOUSE_LL 零锁读取
static EDIT_HWND_RAW: AtomicIsize = AtomicIsize::new(0);
static EDIT_HOOK_RAW: AtomicIsize = AtomicIsize::new(0);
static LAST_CLICK_MS: AtomicU64 = AtomicU64::new(0);
static LAST_CLICK_X: AtomicI32 = AtomicI32::new(0);
static LAST_CLICK_Y: AtomicI32 = AtomicI32::new(0);
static INPUT_BOX_L: AtomicI32 = AtomicI32::new(0);
static INPUT_BOX_T: AtomicI32 = AtomicI32::new(0);
static INPUT_BOX_R: AtomicI32 = AtomicI32::new(0);
static INPUT_BOX_B: AtomicI32 = AtomicI32::new(0);
static AUX_POPUP_1: AtomicIsize = AtomicIsize::new(0);
static AUX_POPUP_2: AtomicIsize = AtomicIsize::new(0);
static EDIT_IS_OPEN: AtomicBool = AtomicBool::new(false);
static SUPPRESS_OWNER_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
static SWALLOW_NEXT_RETURN_CHAR: AtomicU32 = AtomicU32::new(0);

/// 注册当前辅助浮窗 HWND（剪贴板与常用短语），供编辑窗外部双击排除规则实时读取。
pub fn set_auxiliary_popup_hwnds(clipboard_hwnd: HWND, phrase_hwnd: HWND) {
    AUX_POPUP_1.store(clipboard_hwnd.0 as isize, Ordering::Relaxed);
    AUX_POPUP_2.store(phrase_hwnd.0 as isize, Ordering::Relaxed);
}

/// 查询编辑弹窗当前句柄（若打开）。
pub fn active_todo_edit_hwnd() -> Option<HWND> {
    let raw = EDIT_HWND_RAW.load(Ordering::Relaxed);
    if raw != 0 {
        Some(HWND(raw as *mut c_void))
    } else {
        None
    }
}

/// 当前编辑弹窗是否打开。
pub fn is_todo_edit_open() -> bool {
    EDIT_IS_OPEN.load(Ordering::Acquire)
}

/// 底层待办主窗是否应屏蔽鼠标交互与窗口激活：
/// 1) 编辑弹窗存活期间全程屏蔽；
/// 2) 双击外部/原位关闭后的极短抑制窗（`220ms`）内继续吸收第 2 击残余鼠标事件，防止透传重开新窗。
pub fn should_block_owner_input() -> bool {
    if EDIT_IS_OPEN.load(Ordering::Acquire) {
        return true;
    }
    let until = SUPPRESS_OWNER_UNTIL_MS.load(Ordering::Acquire);
    until != 0 && unsafe { GetTickCount64() } < until
}

fn mark_owner_input_suppressed(now_ms: u64) {
    SUPPRESS_OWNER_UNTIL_MS.store(
        now_ms.saturating_add(OWNER_SUPPRESS_AFTER_DBLCLK_MS),
        Ordering::Release,
    );
}

/// 主动关闭取消当前编辑弹窗。
pub fn close_todo_edit_dialog() {
    if let Some(hwnd) = active_todo_edit_hwnd() {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

struct EditDialogState {
    hwnd: HWND,
    dpi: u32,
    width_dip: f32,
    height_dip: f32,
    is_new: bool,
    palette: ThemePalette,
    gpu: Rc<SharedGpu>,
    surface: Option<WindowSurface>,
    rich: WindowlessRichEdit,
    input_frame_dip: RectF,
    on_done: Option<Box<dyn FnOnce(Option<String>)>>,
    submitted: bool,
}

thread_local! {
    static EDIT_STATE: RefCell<Option<EditDialogState>> = const { RefCell::new(None) };
    static EDIT_REG: RefCell<bool> = const { RefCell::new(false) };
}

/// 打开新建或编辑待办弹窗（相对 `owner_hwnd` 居中，跟随其置顶层级）。
pub fn open_todo_edit_dialog(
    owner_hwnd: HWND,
    owner_pinned: bool,
    initial_text: Option<&str>,
    gpu: Rc<SharedGpu>,
    palette: ThemePalette,
    on_done: impl FnOnce(Option<String>) + 'static,
) {
    // 若已有旧编辑窗，先关闭并清零残留回车吞字标志与旧抑制窗
    close_todo_edit_dialog();
    SUPPRESS_OWNER_UNTIL_MS.store(0, Ordering::Release);
    SWALLOW_NEXT_RETURN_CHAR.store(0, Ordering::Relaxed);
    ensure_class_registered();

    let is_new = initial_text.is_none();
    let m = gpu.content_metrics();
    let font_dip = m.edit_font;
    let header_h = header_total_h_dip(m);
    let init_w_dip = m.edit_win_w;
    let min_inner = min_input_inner_dip(font_dip);
    let dpi = unsafe { GetDpiForWindow(owner_hwnd).max(96) };
    let scale = dpi as f32 / 96.0;
    let init_h_dip =
        OUTER_PAD_TOP + header_h + (min_inner + INPUT_PAD_Y * 2.0) + bottom_total_h_dip(m);
    let w_px = (init_w_dip * scale).round() as i32;
    let h_px = (init_h_dip * scale).round() as i32;

    let (x, y) = compute_center_over_owner(owner_hwnd, w_px, h_px);
    let mut ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW;
    if owner_pinned {
        ex |= WS_EX_TOPMOST;
    }

    let hwnd = unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let Ok(h) = CreateWindowExW(
            ex,
            EDIT_CLASS,
            if is_new { w!("WinKit 新建待办") } else { w!("WinKit 编辑待办") },
            WS_POPUP,
            x,
            y,
            w_px,
            h_px,
            Some(owner_hwnd),
            None,
            Some(hinst),
            None,
        ) else {
            return;
        };
        h
    };

    let actual_dpi = unsafe { GetDpiForWindow(hwnd).max(96) };
    let actual_scale = actual_dpi as f32 / 96.0;
    let input_frame_dip =
        compute_input_frame_dip(init_w_dip, init_h_dip, header_h, bottom_total_h_dip(m), min_inner);
    let inner_px = compute_inner_rect_px(input_frame_dip, actual_scale);

    let Ok(mut rich) = WindowlessRichEdit::new(
        hwnd,
        EditKind::MultiLineTodo,
        0x5200,
        inner_px,
        actual_dpi,
        font_dip,
        400,
        palette.is_dark,
    ) else {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return;
    };

    if let Some(txt) = initial_text {
        let lim = limit_todo_virtual_length(txt);
        rich.set_text(&lim.safe_text, true);
    }

    let mut surface = WindowSurface::new(&gpu, hwnd).ok();
    let mut state = EditDialogState {
        hwnd,
        dpi: actual_dpi,
        width_dip: init_w_dip,
        height_dip: init_h_dip,
        is_new,
        palette,
        gpu: Rc::clone(&gpu),
        surface: None,
        rich,
        input_frame_dip,
        on_done: Some(Box::new(on_done)),
        submitted: false,
    };

    let (target_h_dip, fits_without_scroll) = measure_desired_dialog_height_dip(&state);
    state.height_dip = target_h_dip;
    state.input_frame_dip = compute_input_frame_dip(
        state.width_dip,
        target_h_dip,
        header_h,
        bottom_total_h_dip(m),
        min_inner,
    );
    let new_w_px = (state.width_dip * actual_scale).round() as i32;
    let new_h_px = (target_h_dip * actual_scale).round() as i32;
    let (cx, cy) = compute_center_over_owner(owner_hwnd, new_w_px, new_h_px);
    let new_inner_px = compute_inner_rect_px(state.input_frame_dip, actual_scale);
    state
        .rich
        .set_bounds_and_theme(new_inner_px, actual_dpi, palette.is_dark);
    if fits_without_scroll {
        state.rich.reset_scroll_top_and_refresh_caret();
    }

    unsafe {
        let z = if owner_pinned {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        let _ = SetWindowPos(hwnd, Some(z), cx, cy, new_w_px, new_h_px, SWP_NOACTIVATE);
    }

    if let Some(surf) = surface.as_mut() {
        let _ = surf.ensure_sized(
            &gpu,
            new_w_px as u32,
            new_h_px as u32,
            actual_dpi,
            RADIUS_WINDOW,
        );
    }
    state.surface = surface;

    EDIT_HWND_RAW.store(hwnd.0 as isize, Ordering::Relaxed);
    EDIT_IS_OPEN.store(true, Ordering::Relaxed);
    update_input_screen_rect_atoms(hwnd, state.input_frame_dip, actual_scale);

    EDIT_STATE.with(|cell| {
        *cell.borrow_mut() = Some(state);
    });

    apply_window_backdrop(hwnd, palette.is_dark);
    install_external_dblclk_hook();

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        let _ = SetTimer(Some(hwnd), TIMER_CARET_BLINK, 260, None);
    }

    EDIT_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            st.rich.set_focus(true);
            // 编辑已有待办打开默认全选，新建待办聚焦空输入框
            if !st.is_new {
                st.rich.set_selection(0, -1);
            }
        }
    });
    render_edit();
}

/// 刷新主题色板与内容字号（如系统主题变动或设置页实时预览字号）。
pub fn update_todo_edit_theme(palette: ThemePalette) {
    let info = EDIT_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            st.palette = palette;
            let m = st.gpu.content_metrics();
            let width_changed = (m.edit_win_w - st.width_dip).abs() >= 0.5;
            st.width_dip = m.edit_win_w;
            st.rich.set_font_dip(m.edit_font);
            let scale = st.dpi as f32 / 96.0;
            let min_inner = min_input_inner_dip(m.edit_font);
            st.input_frame_dip = compute_input_frame_dip(
                st.width_dip,
                st.height_dip,
                header_total_h_dip(m),
                bottom_total_h_dip(m),
                min_inner,
            );
            let rc = compute_inner_rect_px(st.input_frame_dip, scale);
            st.rich.set_bounds_and_theme(rc, st.dpi, palette.is_dark);
            let mut resize_plan = None;
            if width_changed {
                let w_px = (st.width_dip * scale).round().max(1.0) as u32;
                let h_px = (st.height_dip * scale).round().max(1.0) as u32;
                if let Some(surf) = st.surface.as_mut() {
                    let _ = surf.ensure_sized(&st.gpu, w_px, h_px, st.dpi, RADIUS_WINDOW);
                }
                resize_plan = Some((w_px as i32, h_px as i32, st.input_frame_dip, scale));
            }
            return Some((st.hwnd, resize_plan));
        }
        None
    });
    if let Some((hwnd, resize_plan)) = info {
        apply_window_backdrop(hwnd, palette.is_dark);
        if let Some((w_px, h_px, frame_dip, scale)) = resize_plan {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    w_px,
                    h_px,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            update_input_screen_rect_atoms(hwnd, frame_dip, scale);
        }
        sync_adaptive_height_outside_borrow();
        render_edit();
    }
}

fn compute_input_frame_dip(
    dialog_w_dip: f32,
    dialog_h_dip: f32,
    header_h_dip: f32,
    bottom_h_dip: f32,
    min_inner_dip: f32,
) -> RectF {
    let top = OUTER_PAD_TOP + header_h_dip;
    let min_frame_h = min_inner_dip + INPUT_PAD_Y * 2.0;
    let h = (dialog_h_dip - top - bottom_h_dip).max(min_frame_h);
    RectF::new(OUTER_PAD_X, top, dialog_w_dip - OUTER_PAD_X * 2.0, h)
}

fn compute_inner_rect_px(frame_dip: RectF, scale: f32) -> RECT {
    let frame_l = (frame_dip.x * scale).round() as i32;
    let frame_t = (frame_dip.y * scale).round() as i32;
    let frame_r = (frame_dip.right() * scale).round() as i32;
    let frame_b = (frame_dip.bottom() * scale).round() as i32;
    let pad_x = (INPUT_PAD_X * scale).round() as i32;
    // 上边距取 round、下边距取 floor：既确保 inner_h >= 实测自然行高杜绝误滚，又让 125%/150% 非整数缩放下光标上下留白对称（误差 <= 1px）
    let pad_top = (INPUT_PAD_Y * scale).round() as i32;
    let pad_bot = (INPUT_PAD_Y * scale).floor() as i32;
    RECT {
        left: frame_l + pad_x,
        top: frame_t + pad_top,
        right: (frame_r - pad_x).max(frame_l + pad_x + 10),
        bottom: (frame_b - pad_bot).max(frame_t + pad_top + 10),
    }
}

fn measure_desired_dialog_height_dip(state: &EditDialogState) -> (f32, bool) {
    let m = state.gpu.content_metrics();
    let font_dip = m.edit_font;
    let header_h = header_total_h_dip(m);
    let min_inner = min_input_inner_dip(font_dip);
    let max_inner = max_input_inner_dip(font_dip);
    let scale = state.dpi as f32 / 96.0;
    let inner_w_px = ((state.width_dip - OUTER_PAD_X * 2.0 - INPUT_PAD_X * 2.0) * scale)
        .round()
        .max(40.0) as i32;
    let nat_px = state.rich.measure_natural_height_px(inner_w_px);
    let raw_nat_dip = nat_px as f32 / scale;
    let fits_without_scroll = raw_nat_dip <= max_inner;
    let nat_dip = raw_nat_dip.clamp(min_inner, max_inner);
    let input_h_dip = nat_dip + INPUT_PAD_Y * 2.0;
    (
        OUTER_PAD_TOP + header_h + input_h_dip + bottom_total_h_dip(m),
        fits_without_scroll,
    )
}

fn sync_adaptive_height_outside_borrow() {
    let resize_plan = EDIT_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        let (desired_h, fits_without_scroll) = measure_desired_dialog_height_dip(st);
        if (desired_h - st.height_dip).abs() < 0.5 {
            if fits_without_scroll {
                st.rich.reset_scroll_top_and_refresh_caret();
            }
            return None;
        }
        st.height_dip = desired_h;
        let m = st.gpu.content_metrics();
        let min_inner = min_input_inner_dip(m.edit_font);
        st.input_frame_dip = compute_input_frame_dip(
            st.width_dip,
            desired_h,
            header_total_h_dip(m),
            bottom_total_h_dip(m),
            min_inner,
        );
        let scale = st.dpi as f32 / 96.0;
        let inner_px = compute_inner_rect_px(st.input_frame_dip, scale);
        st.rich.set_bounds_and_theme(inner_px, st.dpi, st.palette.is_dark);
        if fits_without_scroll {
            st.rich.reset_scroll_top_and_refresh_caret();
        }
        let w_px = (st.width_dip * scale).round() as u32;
        let h_px = (desired_h * scale).round() as u32;
        if let Some(surf) = st.surface.as_mut() {
            let _ = surf.ensure_sized(&st.gpu, w_px, h_px, st.dpi, RADIUS_WINDOW);
        }
        Some((st.hwnd, w_px as i32, h_px as i32, st.input_frame_dip, scale))
    });

    if let Some((hwnd, w_px, h_px, frame_dip, scale)) = resize_plan {
        unsafe {
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_ok() {
                let (work, _) = monitor_work_area_for_hwnd_px(hwnd);
                let mut ny = rc.top;
                if ny + h_px > work.bottom {
                    ny = (work.bottom - h_px).max(work.top);
                }
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    rc.left,
                    ny,
                    w_px,
                    h_px,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        update_input_screen_rect_atoms(hwnd, frame_dip, scale);
    }
}

fn update_input_screen_rect_atoms(hwnd: HWND, frame_dip: RectF, scale: f32) {
    unsafe {
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_ok() {
            INPUT_BOX_L.store(rc.left + (frame_dip.x * scale).round() as i32, Ordering::Relaxed);
            INPUT_BOX_T.store(rc.top + (frame_dip.y * scale).round() as i32, Ordering::Relaxed);
            INPUT_BOX_R.store(
                rc.left + (frame_dip.right() * scale).round() as i32,
                Ordering::Relaxed,
            );
            INPUT_BOX_B.store(
                rc.top + (frame_dip.bottom() * scale).round() as i32,
                Ordering::Relaxed,
            );
        }
    }
}

fn compute_center_over_owner(owner_hwnd: HWND, w_px: i32, h_px: i32) -> (i32, i32) {
    unsafe {
        let (work, _) = monitor_work_area_for_hwnd_px(owner_hwnd);
        let mut rc = RECT::default();
        let (mut x, mut y) = if GetWindowRect(owner_hwnd, &mut rc).is_ok() {
            (
                rc.left + ((rc.right - rc.left) - w_px) / 2,
                rc.top + ((rc.bottom - rc.top) - h_px) / 2,
            )
        } else {
            (
                work.left + ((work.right - work.left) - w_px) / 2,
                work.top + ((work.bottom - work.top) - h_px) / 2,
            )
        };
        x = x.clamp(work.left, (work.right - w_px).max(work.left));
        y = y.clamp(work.top, (work.bottom - h_px).max(work.top));
        (x, y)
    }
}

fn render_edit() {
    EDIT_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return;
        };
        let Some(st) = guard.as_mut() else {
            return;
        };
        let Some(surf) = st.surface.as_mut() else {
            return;
        };
        let gpu = &st.gpu;
        let p = &st.palette;
        let w_dip = st.width_dip;
        let h_dip = st.height_dip;
        let frame = st.input_frame_dip;
        let title = if st.is_new { "新建待办" } else { "编辑待办" };
        let focused = st.rich.is_focused();
        let rich = &st.rich;

        let _ = surf.render(gpu, |ctx| {
            draw_window_shell(ctx, w_dip, h_dip, p, false);

            let m = gpu.content_metrics();
            let fmt_title = gpu.fmt_title();
            draw_text(
                ctx,
                title,
                &fmt_title,
                RectF::new(
                    OUTER_PAD_X,
                    OUTER_PAD_TOP,
                    (w_dip - OUTER_PAD_X * 2.0).max(80.0),
                    title_h_dip(m),
                ),
                p.text_primary,
            );

            draw_input_frame(ctx, frame, focused, false, p);
            let caret_col = if p.is_dark { p.accent_text } else { p.brand };
            rich.draw_d2d(ctx, caret_col);

            // 底部极简快捷键提示行（低对比度辅助信息）
            let fmt_hint = gpu.fmt_meta_center();
            let mut hint_col = p.text_tertiary;
            hint_col.a *= 0.85;
            draw_text(
                ctx,
                "Enter 保存   Shift+Enter 换行   Esc 取消",
                &fmt_hint,
                RectF::new(
                    OUTER_PAD_X,
                    frame.bottom() + HINT_GAP_TOP,
                    (w_dip - OUTER_PAD_X * 2.0).max(80.0),
                    hint_h_dip(m),
                ),
                hint_col,
            );
        });
    });
}

fn commit_and_close(submit: bool) {
    let plan = EDIT_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        if st.submitted {
            return None;
        }
        st.submitted = true;
        let result = if submit {
            let raw = st.rich.get_text();
            let lim = limit_todo_virtual_length(&raw);
            Some(lim.safe_text.trim().to_string())
        } else {
            None
        };
        let cb = st.on_done.take();
        Some((st.hwnd, cb, result))
    });

    if let Some((hwnd, cb, result)) = plan {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        if let Some(cb) = cb {
            cb(result);
        }
    }
}

fn enforce_text_limit_if_needed() {
    EDIT_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return;
        };
        let Some(st) = guard.as_mut() else {
            return;
        };
        // 中文输入法组词期间严禁回写文本打断预编辑
        if st.rich.is_ime_composing() {
            return;
        }
        let raw = st.rich.get_text();
        let lim = limit_todo_virtual_length(&raw);
        if lim.is_exceeded && lim.safe_text != raw {
            let (sel_start, _) = st.rich.get_selection();
            st.rich.set_text(&lim.safe_text, false);
            // RichEdit 启用 SES_XLTCRCRLFTOCR 后内部换行占 1 个字符索引，按 \r 长度钳制光标
            let max_cp = lim.safe_text.replace("\r\n", "\r").encode_utf16().count() as i32;
            let pos = sel_start.clamp(0, max_cp);
            st.rich.set_selection(pos, pos);
        }
    });
}

fn install_external_dblclk_hook() {
    uninstall_external_dblclk_hook();
    LAST_CLICK_MS.store(0, Ordering::Relaxed);

    unsafe {
        let hmod = GetModuleHandleW(None).ok();
        let mut hhk = SetWindowsHookExW(
            WH_MOUSE_LL,
            Some(edit_mouse_ll_proc),
            hmod.map(Into::into),
            0,
        )
        .ok();
        if hhk.is_none() {
            // 严格对齐 C# EditDialog 20ms 重试 1 次契约
            thread::sleep(Duration::from_millis(20));
            hhk = SetWindowsHookExW(
                WH_MOUSE_LL,
                Some(edit_mouse_ll_proc),
                hmod.map(Into::into),
                0,
            )
            .ok();
        }
        if let Some(h) = hhk {
            EDIT_HOOK_RAW.store(h.0 as isize, Ordering::Relaxed);
        }
    }
}

fn uninstall_external_dblclk_hook() {
    let raw = EDIT_HOOK_RAW.swap(0, Ordering::AcqRel);
    if raw != 0 {
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(raw as *mut c_void));
        }
    }
}

unsafe extern "system" fn edit_mouse_ll_proc(
    ncode: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if ncode >= 0 && wparam.0 as u32 == WM_LBUTTONDOWN && lparam.0 != 0 {
        let edit_raw = EDIT_HWND_RAW.load(Ordering::Relaxed);
        if edit_raw != 0 {
            let ms = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            let pt = ms.pt;
            let now = unsafe { GetTickCount64() };
            let prev = LAST_CLICK_MS.swap(now, Ordering::Relaxed);
            let px = LAST_CLICK_X.swap(pt.x, Ordering::Relaxed);
            let py = LAST_CLICK_Y.swap(pt.y, Ordering::Relaxed);

            let dbl_ms = u64::from(unsafe { GetDoubleClickTime() }).max(200);
            let max_dx = unsafe { GetSystemMetrics(SM_CXDOUBLECLK) }.max(4);
            let max_dy = unsafe { GetSystemMetrics(SM_CYDOUBLECLK) }.max(4);

            if prev > 0
                && now.saturating_sub(prev) <= dbl_ms
                && (pt.x - px).abs() <= max_dx
                && (pt.y - py).abs() <= max_dy
            {
                // 排除规则 1：输入框外框物理矩形内部（保留双击选词）；规则 2 迁至 UI 主线程零阻塞判定
                let in_input = pt.x >= INPUT_BOX_L.load(Ordering::Relaxed)
                    && pt.x <= INPUT_BOX_R.load(Ordering::Relaxed)
                    && pt.y >= INPUT_BOX_T.load(Ordering::Relaxed)
                    && pt.y <= INPUT_BOX_B.load(Ordering::Relaxed);

                if !in_input {
                    LAST_CLICK_MS.store(0, Ordering::Relaxed);
                    // 提前写入短抑制窗，彻底吸收第 2 击残余 WM_LBUTTONDBLCLK/WM_LBUTTONUP，防止原地双击关窗后透传给底层待办窗重开新框
                    mark_owner_input_suppressed(now);
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(edit_raw as *mut c_void)),
                            WM_APP_EXTERNAL_DBLCLK,
                            WPARAM(pt.x as isize as usize),
                            LPARAM(pt.y as isize),
                        );
                    }
                }
            }
        }
    }

    let hhk_raw = EDIT_HOOK_RAW.load(Ordering::Relaxed);
    let hhk = if hhk_raw != 0 {
        Some(HHOOK(hhk_raw as *mut c_void))
    } else {
        None
    };
    unsafe { CallNextHookEx(hhk, ncode, wparam, lparam) }
}

fn ensure_class_registered() {
    EDIT_REG.with(|flag| {
        if *flag.borrow() {
            return;
        }
        register_window_class(EDIT_CLASS, Some(edit_wnd_proc), true);
        *flag.borrow_mut() = true;
    });
}

unsafe extern "system" fn edit_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => paint_window(hwnd, render_edit),
        WM_SETFOCUS => {
            unsafe {
                let _ = SetTimer(Some(hwnd), TIMER_CARET_BLINK, 260, None);
            }
            EDIT_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    st.rich.set_focus(true);
                }
            });
            render_edit();
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_CARET_BLINK);
            }
            EDIT_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    st.rich.set_focus(false);
                }
            });
            render_edit();
            LRESULT(0)
        }
        WM_APP_EXTERNAL_DBLCLK => {
            let pt = POINT {
                x: wparam.0 as isize as i32,
                y: lparam.0 as i32,
            };
            // 在 UI 线程通过非阻塞 EnumThreadWindows 判定是否落在剪贴板/常用短语辅助浮窗内
            let aux = [
                HWND(AUX_POPUP_1.load(Ordering::Relaxed) as *mut c_void),
                HWND(AUX_POPUP_2.load(Ordering::Relaxed) as *mut c_void),
            ];
            if !is_point_in_auxiliary_popup(pt, &aux) {
                commit_and_close(true);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            let tid = wparam.0;
            if tid == TIMER_CARET_BLINK {
                render_edit();
                return LRESULT(0);
            }
            let handled = EDIT_STATE.with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .and_then(|mut g| g.as_mut().map(|st| st.rich.handle_timer(tid)))
                    .unwrap_or(false)
            });
            if handled {
                render_edit();
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam.0 as u16;
            let shift_down = unsafe { (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
            let ctrl_down =
                unsafe { (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
            let win_down = unsafe {
                ((GetAsyncKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0)
                    || ((GetAsyncKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0)
            };

            if vk == VK_ESCAPE.0 {
                commit_and_close(false);
                return LRESULT(0);
            }
            if vk == VK_S.0 && (ctrl_down || win_down) {
                commit_and_close(true);
                return LRESULT(0);
            }
            if vk == VK_RETURN.0 {
                let composing = EDIT_STATE.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|g| g.as_ref().map(|st| st.rich.is_ime_composing()))
                        .unwrap_or(false)
                });
                if !composing {
                    if shift_down || ctrl_down {
                        SWALLOW_NEXT_RETURN_CHAR.store(1, Ordering::Relaxed);
                        EDIT_STATE.with(|cell| {
                            if let Ok(mut guard) = cell.try_borrow_mut()
                                && let Some(st) = guard.as_mut()
                            {
                                st.rich.insert_newline_undoable();
                            }
                        });
                        enforce_text_limit_if_needed();
                        sync_adaptive_height_outside_borrow();
                        render_edit();
                        return LRESULT(0);
                    } else {
                        commit_and_close(true);
                        return LRESULT(0);
                    }
                }
            } else {
                SWALLOW_NEXT_RETURN_CHAR.store(0, Ordering::Relaxed);
            }

            let changed = EDIT_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                let _ = st.rich.handle_window_message(msg, wparam, lparam);
                st.rich.take_text_changed() || st.rich.take_needs_redraw()
            });
            if changed {
                enforce_text_limit_if_needed();
                sync_adaptive_height_outside_borrow();
                render_edit();
            }
            LRESULT(0)
        }
        WM_CHAR | WM_DEADCHAR | WM_UNICHAR => {
            if msg == WM_CHAR
                && (wparam.0 == '\r' as usize || wparam.0 == '\n' as usize)
                && SWALLOW_NEXT_RETURN_CHAR.swap(0, Ordering::Relaxed) != 0
            {
                return LRESULT(0);
            }
            EDIT_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    let _ = st.rich.handle_window_message(msg, wparam, lparam);
                }
            });
            enforce_text_limit_if_needed();
            sync_adaptive_height_outside_borrow();
            render_edit();
            LRESULT(0)
        }
        WM_IME_SETCONTEXT
        | WM_IME_STARTCOMPOSITION
        | WM_IME_COMPOSITION
        | WM_IME_ENDCOMPOSITION
        | WM_IME_CHAR
        | WM_IME_NOTIFY
        | WM_IME_REQUEST
        | WM_INPUTLANGCHANGE => {
            let res = EDIT_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = guard.as_mut()?;
                st.rich.handle_window_message(msg, wparam, lparam)
            });
            if matches!(msg, WM_IME_ENDCOMPOSITION | WM_IME_CHAR) {
                enforce_text_limit_if_needed();
            }
            if matches!(msg, WM_IME_COMPOSITION | WM_IME_ENDCOMPOSITION | WM_IME_CHAR) {
                sync_adaptive_height_outside_borrow();
            }
            render_edit();
            if msg == WM_IME_SETCONTEXT {
                let stripped = LPARAM(lparam.0 & !(0x8000_0000_u32 as isize));
                return unsafe { DefWindowProcW(hwnd, msg, wparam, stripped) };
            }
            res.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
            let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let in_input_frame = EDIT_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                let scale = st.dpi as f32 / 96.0;
                let inside = st.input_frame_dip.contains(x_px / scale, y_px / scale);
                if inside {
                    let clamped = st.rich.clamp_client_lparam(lparam);
                    let _ = st.rich.handle_window_message(msg, wparam, clamped);
                }
                inside
            });
            if in_input_frame {
                render_edit();
            } else if msg == WM_LBUTTONDBLCLK {
                mark_owner_input_suppressed(unsafe { GetTickCount64() });
                commit_and_close(true);
            } else {
                begin_caption_drag_and_clamp(hwnd);
                // 拖拽移动结束后刷新物理矩形原子坐标
                EDIT_STATE.with(|cell| {
                    if let Ok(guard) = cell.try_borrow()
                        && let Some(st) = guard.as_ref()
                    {
                        update_input_screen_rect_atoms(
                            hwnd,
                            st.input_frame_dip,
                            st.dpi as f32 / 96.0,
                        );
                    }
                });
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            EDIT_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                    && st.rich.has_capture()
                {
                    let _ = st.rich.handle_window_message(msg, wparam, lparam);
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_MOUSEMOVE | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MOUSEWHEEL | WM_KEYUP => {
            let needs_draw = EDIT_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                let x_px = (lparam.0 & 0xFFFF) as i16 as i32;
                let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if msg == WM_MOUSEMOVE {
                    let _ = st.rich.update_cursor_at(x_px, y_px);
                }
                if msg == WM_KEYUP
                    || st.rich.has_capture()
                    || st.input_frame_dip.contains(
                        x_px as f32 / (st.dpi as f32 / 96.0),
                        y_px as f32 / (st.dpi as f32 / 96.0),
                    )
                {
                    let clamped = if msg == WM_KEYUP || msg == WM_MOUSEWHEEL {
                        lparam
                    } else {
                        st.rich.clamp_client_lparam(lparam)
                    };
                    let _ = st.rich.handle_window_message(msg, wparam, clamped);
                }
                st.rich.take_needs_redraw()
            });
            if needs_draw {
                render_edit();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = ((wparam.0 & 0xFFFF) as u32).max(96);
            let rect_opt = if lparam.0 != 0 {
                Some(unsafe { *(lparam.0 as *const RECT) })
            } else {
                None
            };
            let resized = EDIT_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = guard.as_mut()?;
                st.dpi = new_dpi;
                let scale = new_dpi as f32 / 96.0;
                // 先更新 RichEdit 内部 DPI 与字体度量，再基于新 DPI 测量自然行高，防止错配截断
                let approx_inner_px = compute_inner_rect_px(st.input_frame_dip, scale);
                st.rich
                    .set_bounds_and_theme(approx_inner_px, new_dpi, st.palette.is_dark);
                let (desired_h, fits_without_scroll) = measure_desired_dialog_height_dip(st);
                st.height_dip = desired_h;
                let m = st.gpu.content_metrics();
                let min_inner = min_input_inner_dip(m.edit_font);
                st.input_frame_dip = compute_input_frame_dip(
                    st.width_dip,
                    desired_h,
                    header_total_h_dip(m),
                    bottom_total_h_dip(m),
                    min_inner,
                );
                let inner_px = compute_inner_rect_px(st.input_frame_dip, scale);
                st.rich
                    .set_bounds_and_theme(inner_px, new_dpi, st.palette.is_dark);
                if fits_without_scroll {
                    st.rich.reset_scroll_top_and_refresh_caret();
                }
                let pw = (st.width_dip * scale).round().max(1.0) as u32;
                let ph = (desired_h * scale).round().max(1.0) as u32;
                if let Some(surf) = st.surface.as_mut() {
                    let _ = surf.ensure_sized(&st.gpu, pw, ph, new_dpi, RADIUS_WINDOW);
                }
                Some((pw as i32, ph as i32, st.input_frame_dip, scale))
            });
            if let Some((pw, ph, frame_dip, scale)) = resized {
                if let Some(rc) = rect_opt {
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            rc.left,
                            rc.top,
                            pw,
                            ph,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
                update_input_screen_rect_atoms(hwnd, frame_dip, scale);
            }
            render_edit();
            LRESULT(0)
        }
        WM_DESTROY => {
            uninstall_external_dblclk_hook();
            SWALLOW_NEXT_RETURN_CHAR.store(0, Ordering::Relaxed);
            EDIT_HWND_RAW.store(0, Ordering::Relaxed);
            EDIT_IS_OPEN.store(false, Ordering::Relaxed);
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_CARET_BLINK);
            }
            let leftover_cb = EDIT_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(mut st) = guard.take()
                {
                    if let Some(mut surf) = st.surface.take() {
                        surf.release_buffers(&st.gpu);
                    }
                    if !st.submitted {
                        return st.on_done.take();
                    }
                }
                None
            });
            if let Some(cb) = leftover_cb {
                cb(None);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_input_block_covers_open_and_post_close_suppression_window() {
        EDIT_IS_OPEN.store(false, Ordering::Release);
        SUPPRESS_OWNER_UNTIL_MS.store(0, Ordering::Release);
        assert!(!should_block_owner_input());

        EDIT_IS_OPEN.store(true, Ordering::Release);
        assert!(should_block_owner_input());

        let now = unsafe { GetTickCount64() };
        mark_owner_input_suppressed(now);
        EDIT_IS_OPEN.store(false, Ordering::Release);
        // 编辑窗刚关闭后仍处于 220ms 抑制窗口内，吞掉双击残余鼠标事件
        assert!(should_block_owner_input());

        // 抑制窗口过期后恢复底层待办窗正常响应
        SUPPRESS_OWNER_UNTIL_MS.store(now.saturating_sub(1), Ordering::Release);
        assert!(!should_block_owner_input());
        SUPPRESS_OWNER_UNTIL_MS.store(0, Ordering::Release);
    }
}
