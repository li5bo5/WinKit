//! 自绘系统托盘右键弹出菜单（与主窗口共享 `SharedGpu` + `WindowSurface` + `ThemePalette`，风格完全统一）。

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowRect, HWND_TOPMOST,
    SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos, ShowWindow, WA_INACTIVE,
    WM_ACTIVATE, WM_CAPTURECHANGED, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::domain::window_layout::RectPx;
use crate::platform::hooks::set_tray_menu_visible;
use crate::platform::theme_sys::ThemePalette;
use crate::platform::tray::TrayMenuAction;
use crate::platform::win_layer::{force_set_foreground_window, monitor_work_area_for_point_px};
use crate::ui::backdrop::apply_window_backdrop;
use crate::ui::gpu::SharedGpu;
use crate::ui::surface::WindowSurface;
use crate::ui::tokens::RADIUS_WINDOW;
use crate::ui::widgets::{
    RectF, draw_hairline_separator_inset, draw_row_highlight_state, draw_text, draw_window_shell,
};
use crate::ui::windows::window_shell::{
    apply_wm_dpichanged, paint_window, register_window_class, release_window_capture,
    set_window_capture, track_mouse_leave,
};

const TRAY_MENU_CLASS: PCWSTR = w!("WinKit_TrayContextMenu_v3");
const PAD_Y: f32 = 6.0;
const SEP_H: f32 = 9.0;

fn menu_dimensions(gpu: &SharedGpu) -> (f32, f32, f32) {
    let m = gpu.content_metrics();
    let menu_w = m.tray_menu_w;
    let item_h = m.tray_item_h;
    let menu_h = PAD_Y * 2.0 + item_h * 4.0 + SEP_H;
    (menu_w, menu_h, item_h)
}

/// 托盘菜单刚弹出后的失焦保护期，免疫 Win11 任务栏右键焦点交接导致的瞬时 `WA_INACTIVE`。
const INACTIVE_GRACE_MS: u64 = 280;

const MENU_ITEMS: &[(&str, TrayMenuAction)] = &[
    ("待办历史", TrayMenuAction::History),
    ("偏好设置", TrayMenuAction::Settings),
    ("关于", TrayMenuAction::About),
    ("退出", TrayMenuAction::Exit),
];

struct TrayMenuState {
    hwnd: HWND,
    dpi: u32,
    menu_w: f32,
    menu_h: f32,
    item_h: f32,
    palette: ThemePalette,
    gpu: Rc<SharedGpu>,
    surface: Option<WindowSurface>,
    hovered_idx: Option<usize>,
    pressed_idx: Option<usize>,
    opened_at: Instant,
    on_select: Option<Box<dyn FnOnce(TrayMenuAction)>>,
}

thread_local! {
    static TRAY_MENU_STATE: RefCell<Option<TrayMenuState>> = const { RefCell::new(None) };
    static TRAY_MENU_REG: RefCell<bool> = const { RefCell::new(false) };
}

/// 当前托盘右键菜单是否打开。
pub fn is_tray_menu_open() -> bool {
    TRAY_MENU_STATE.with(|cell| cell.try_borrow().ok().is_some_and(|g| g.is_some()))
}

fn compute_menu_popup_rect(
    cursor: POINT,
    work: RectPx,
    scale: f32,
    menu_w: f32,
    menu_h: f32,
) -> (i32, i32, i32, i32) {
    let w_px = (menu_w * scale).round().max(1.0) as i32;
    let h_px = (menu_h * scale).round().max(1.0) as i32;
    let mut x = cursor.x;
    if x + w_px > work.right {
        x = (cursor.x - w_px).max(work.left);
    }
    x = x.clamp(work.left, (work.right - w_px).max(work.left));

    let gap = (2.0 * scale).round() as i32;
    let mut y = cursor.y - h_px - gap;
    if y < work.top {
        y = cursor.y + gap;
    }
    y = y.clamp(work.top, (work.bottom - h_px).max(work.top));
    (x, y, w_px, h_px)
}

/// 在当前鼠标位置弹出与主窗口视觉一致的自绘托盘右键菜单（用完即毁，外部点击 / 失焦自动收起）。
pub fn show_tray_menu(
    gpu: Rc<SharedGpu>,
    palette: ThemePalette,
    on_select: impl FnOnce(TrayMenuAction) + 'static,
) {
    // 防止同一次右键在毫秒内触发多次通知把刚弹出的菜单闪关
    let just_opened = TRAY_MENU_STATE.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.opened_at.elapsed() < Duration::from_millis(120)))
            .unwrap_or(false)
    });
    if just_opened {
        return;
    }

    close_tray_menu();
    ensure_class_registered();

    let (menu_w, menu_h, item_h) = menu_dimensions(&gpu);
    let mut cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cursor);
    }
    let (work, scale) = monitor_work_area_for_point_px(cursor);
    let target_dpi = (scale * 96.0).round().max(96.0) as u32;
    let (x, y, w_px, h_px) = compute_menu_popup_rect(cursor, work, scale, menu_w, menu_h);

    let hwnd = unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let Ok(h) = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            TRAY_MENU_CLASS,
            w!("WinKit 菜单"),
            WS_POPUP,
            x,
            y,
            w_px,
            h_px,
            None,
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
    let (ax, ay, aw, ah) = compute_menu_popup_rect(cursor, work, actual_scale, menu_w, menu_h);
    let phys_w = aw as u32;
    let phys_h = ah as u32;
    if actual_dpi != target_dpi {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                ax,
                ay,
                aw,
                ah,
                SWP_NOACTIVATE,
            );
        }
    }

    let mut surface = WindowSurface::new(&gpu, hwnd).ok();
    if let Some(surf) = surface.as_mut() {
        let _ = surf.ensure_sized(&gpu, phys_w, phys_h, actual_dpi, RADIUS_WINDOW);
    }

    TRAY_MENU_STATE.with(|cell| {
        *cell.borrow_mut() = Some(TrayMenuState {
            hwnd,
            dpi: actual_dpi,
            menu_w,
            menu_h,
            item_h,
            palette,
            gpu,
            surface,
            hovered_idx: None,
            pressed_idx: None,
            opened_at: Instant::now(),
            on_select: Some(Box::new(on_select)),
        });
    });

    set_tray_menu_visible(true);
    apply_window_backdrop(hwnd, palette.is_dark);
    render_tray_menu();
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = force_set_foreground_window(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
}

/// 处理全局鼠标点击外部事件（点击菜单矩形外立即收起关闭）。
pub fn handle_tray_menu_global_mouse_down(screen_x: i32, screen_y: i32) {
    let should_close = TRAY_MENU_STATE.with(|cell| {
        let Ok(guard) = cell.try_borrow() else {
            return false;
        };
        let Some(st) = guard.as_ref() else {
            return false;
        };
        if st.opened_at.elapsed() < Duration::from_millis(80) {
            return false;
        }
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(st.hwnd, &mut rc).is_ok() } {
            !(screen_x >= rc.left
                && screen_x <= rc.right
                && screen_y >= rc.top
                && screen_y <= rc.bottom)
        } else {
            false
        }
    });
    if should_close {
        close_tray_menu();
    }
}

/// 刷新已打开托盘菜单的主题色板与全局字号尺寸。
pub fn update_tray_menu_theme(palette: ThemePalette) {
    let info = TRAY_MENU_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            st.palette = palette;
            let (nw, nh, nih) = menu_dimensions(&st.gpu);
            let size_changed =
                (nw - st.menu_w).abs() >= 0.5 || (nh - st.menu_h).abs() >= 0.5;
            st.menu_w = nw;
            st.menu_h = nh;
            st.item_h = nih;
            let scale = st.dpi as f32 / 96.0;
            let pw = (nw * scale).round().max(1.0) as u32;
            let ph = (nh * scale).round().max(1.0) as u32;
            if size_changed && let Some(surf) = st.surface.as_mut() {
                let _ = surf.ensure_sized(&st.gpu, pw, ph, st.dpi, RADIUS_WINDOW);
            }
            return Some((st.hwnd, size_changed, pw as i32, ph as i32));
        }
        None
    });
    if let Some((hwnd, size_changed, pw, ph)) = info {
        apply_window_backdrop(hwnd, palette.is_dark);
        if size_changed {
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
        render_tray_menu();
    }
}

/// 主动关闭并销毁当前托盘菜单。
pub fn close_tray_menu() {
    let hwnd = TRAY_MENU_STATE.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.hwnd))
    });
    if let Some(hwnd) = hwnd {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn item_rect(idx: usize, menu_w: f32, item_h: f32) -> RectF {
    let extra_sep = if idx >= 2 { SEP_H } else { 0.0 };
    let y = PAD_Y + idx as f32 * item_h + extra_sep;
    RectF::new(5.0, y + 1.0, menu_w - 10.0, item_h - 2.0)
}

fn hit_test_item(st: &TrayMenuState, mx: f32, my: f32) -> Option<usize> {
    (0..MENU_ITEMS.len()).find(|&i| item_rect(i, st.menu_w, st.item_h).contains(mx, my))
}

fn render_tray_menu() {
    TRAY_MENU_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return;
        };
        let Some(st) = guard.as_mut() else {
            return;
        };
        let menu_w = st.menu_w;
        let menu_h = st.menu_h;
        let item_h = st.item_h;
        let Some(surf) = st.surface.as_mut() else {
            return;
        };
        let gpu = &st.gpu;
        let p = &st.palette;
        let hovered = st.hovered_idx;
        let pressed = st.pressed_idx;

        let _ = surf.render(gpu, |ctx| {
            draw_window_shell(ctx, menu_w, menu_h, p, false);

            let fmt_item = gpu.fmt_body_sm();
            for (i, (label, action)) in MENU_ITEMS.iter().enumerate() {
                let rc = item_rect(i, menu_w, item_h);
                let is_hov = hovered == Some(i);
                let is_prs = pressed == Some(i) && is_hov;
                if is_hov {
                    draw_row_highlight_state(ctx, rc, false, is_prs, false, p);
                }
                let is_exit_hot = is_hov && *action == TrayMenuAction::Exit;
                let text_col = if is_exit_hot {
                    p.error_text
                } else {
                    p.text_primary
                };
                let dy = if is_prs { 0.5 } else { 0.0 };
                draw_text(
                    ctx,
                    label,
                    &fmt_item,
                    RectF::new(rc.x + 11.0, rc.y + dy, (rc.w - 18.0).max(20.0), rc.h),
                    text_col,
                );
            }

            let sep_y = PAD_Y + item_h * 2.0 + SEP_H * 0.5;
            draw_hairline_separator_inset(ctx, sep_y, 10.0, menu_w - 10.0, p);
        });
    });
}

fn trigger_item_and_close(idx: usize) {
    let Some((_, action)) = MENU_ITEMS.get(idx).copied() else {
        return;
    };
    let plan = TRAY_MENU_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        let cb = st.on_select.take();
        Some((st.hwnd, cb))
    });
    if let Some((hwnd, cb)) = plan {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        if let Some(cb) = cb {
            cb(action);
        }
    }
}

fn ensure_class_registered() {
    TRAY_MENU_REG.with(|flag| {
        if *flag.borrow() {
            return;
        }
        register_window_class(TRAY_MENU_CLASS, Some(tray_menu_wnd_proc), false);
        *flag.borrow_mut() = true;
    });
}

unsafe extern "system" fn tray_menu_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => paint_window(hwnd, render_tray_menu),
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                let past_grace = TRAY_MENU_STATE.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|g| {
                            g.as_ref()
                                .map(|s| s.opened_at.elapsed() >= Duration::from_millis(INACTIVE_GRACE_MS))
                        })
                        .unwrap_or(true)
                });
                if past_grace {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
            if vk == VK_UP.0 || vk == VK_DOWN.0 {
                TRAY_MENU_STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                    {
                        let n = MENU_ITEMS.len();
                        let next = match st.hovered_idx {
                            None => {
                                if vk == VK_UP.0 {
                                    n - 1
                                } else {
                                    0
                                }
                            }
                            Some(cur) => {
                                if vk == VK_UP.0 {
                                    (cur + n - 1) % n
                                } else {
                                    (cur + 1) % n
                                }
                            }
                        };
                        st.hovered_idx = Some(next);
                    }
                });
                render_tray_menu();
                return LRESULT(0);
            }
            if vk == VK_RETURN.0 {
                let picked = TRAY_MENU_STATE.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|g| g.as_ref().and_then(|s| s.hovered_idx))
                });
                if let Some(idx) = picked {
                    trigger_item_and_close(idx);
                }
                return LRESULT(0);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            track_mouse_leave(hwnd);
            let changed = TRAY_MENU_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                let scale = st.dpi as f32 / 96.0;
                let mx = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                let next = hit_test_item(st, mx, my);
                if next != st.hovered_idx {
                    st.hovered_idx = next;
                    true
                } else {
                    false
                }
            });
            if changed {
                render_tray_menu();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            TRAY_MENU_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    st.hovered_idx = None;
                }
            });
            render_tray_menu();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let captured = TRAY_MENU_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                let scale = st.dpi as f32 / 96.0;
                let mx = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                if let Some(idx) = hit_test_item(st, mx, my) {
                    st.hovered_idx = Some(idx);
                    st.pressed_idx = Some(idx);
                    true
                } else {
                    false
                }
            });
            if captured {
                set_window_capture(hwnd);
                render_tray_menu();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (was_pressed, picked) = TRAY_MENU_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return (false, None);
                };
                let Some(st) = guard.as_mut() else {
                    return (false, None);
                };
                let Some(prev) = st.pressed_idx.take() else {
                    return (false, None);
                };
                let scale = st.dpi as f32 / 96.0;
                let mx = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                let hit = hit_test_item(st, mx, my);
                (true, (hit == Some(prev)).then_some(prev))
            });
            if was_pressed {
                release_window_capture();
                if let Some(idx) = picked {
                    trigger_item_and_close(idx);
                } else {
                    render_tray_menu();
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let need_draw = TRAY_MENU_STATE.with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .and_then(|mut g| g.as_mut().map(|st| st.pressed_idx.take().is_some()))
                    .unwrap_or(false)
            });
            if need_draw {
                render_tray_menu();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let cur_sz = TRAY_MENU_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|st| (st.menu_w, st.menu_h)))
            });
            if let Some((mw, mh)) = cur_sz
                && let Some((new_dpi, _, _)) =
                    apply_wm_dpichanged(hwnd, wparam, lparam, Some((mw, mh)))
            {
                let scale = new_dpi as f32 / 96.0;
                let pw = (mw * scale).round().max(1.0) as u32;
                let ph = (mh * scale).round().max(1.0) as u32;
                TRAY_MENU_STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                    {
                        st.dpi = new_dpi;
                        if let Some(surf) = st.surface.as_mut() {
                            let _ = surf.ensure_sized(&st.gpu, pw, ph, new_dpi, RADIUS_WINDOW);
                        }
                    }
                });
                render_tray_menu();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            set_tray_menu_visible(false);
            TRAY_MENU_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(mut st) = guard.take()
                    && let Some(mut surf) = st.surface.take()
                {
                    surf.release_buffers(&st.gpu);
                }
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
