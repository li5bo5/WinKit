//! 重复运行提示窗口（`260 × 150`，`Topmost`，居中，模态，`Esc`/`Enter`/`Space` 或失焦关闭）。

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN, VK_SPACE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG,
    PostQuitMessage, SW_SHOW, SetForegroundWindow, ShowWindow, TranslateMessage, WA_INACTIVE,
    WM_ACTIVATE, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN, WM_LBUTTONDOWN, WM_PAINT,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::platform::theme_sys::ThemePalette;
use crate::ui::backdrop::apply_window_backdrop;
use crate::ui::gpu::SharedGpu;
use crate::ui::surface::WindowSurface;
use crate::ui::tokens::{H_PAD, RADIUS_WINDOW};
use crate::ui::widgets::{RectF, draw_hairline_separator_inset, draw_text, draw_window_shell};
use crate::ui::windows::window_shell::{
    apply_wm_dpichanged, begin_caption_drag_and_clamp, center_rect_on_primary_px, paint_window,
    register_window_class, sync_window_dpi_size,
};

const ALREADY_CLASS: PCWSTR = w!("WinKit_AlreadyRunningWindow_v3");

struct AlreadyState {
    width_dip: f32,
    height_dip: f32,
    palette: ThemePalette,
    gpu: Rc<SharedGpu>,
    surface: Option<WindowSurface>,
    shown_at: Instant,
}

thread_local! {
    static ALREADY_STATE: RefCell<Option<AlreadyState>> = const { RefCell::new(None) };
    static ALREADY_REG: RefCell<bool> = const { RefCell::new(false) };
}

/// 模态显示“程序已启动”提示窗，关闭后返回以便进程直接退出。
pub fn show_already_running_modal(palette: ThemePalette, content_font_size: i32) {
    let Ok(gpu) = SharedGpu::new().map(Rc::new) else {
        return;
    };
    gpu.set_content_font_size(content_font_size);
    let m = gpu.content_metrics();
    let win_w = m.already_w;
    let win_h = m.already_h;

    ALREADY_REG.with(|flag| {
        if !*flag.borrow() {
            register_window_class(ALREADY_CLASS, Some(already_wnd_proc), false);
            *flag.borrow_mut() = true;
        }
    });

    let (x, y, w_px, h_px, init_dpi) = center_rect_on_primary_px(win_w, win_h);
    let hwnd = unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let Ok(h) = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            ALREADY_CLASS,
            w!("WinKit"),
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

    let actual_dpi = sync_window_dpi_size(hwnd, win_w, win_h, init_dpi);
    let scale = actual_dpi as f32 / 96.0;
    let phys_w = (win_w * scale).round().max(1.0) as u32;
    let phys_h = (win_h * scale).round().max(1.0) as u32;

    let mut surface = WindowSurface::new(&gpu, hwnd).ok();
    if let Some(surf) = surface.as_mut() {
        let _ = surf.ensure_sized(&gpu, phys_w, phys_h, actual_dpi, RADIUS_WINDOW);
    }

    ALREADY_STATE.with(|cell| {
        *cell.borrow_mut() = Some(AlreadyState {
            width_dip: win_w,
            height_dip: win_h,
            palette,
            gpu,
            surface,
            shown_at: Instant::now(),
        });
    });

    apply_window_backdrop(hwnd, palette.is_dark);
    render_already();
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn render_already() {
    ALREADY_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return;
        };
        let Some(st) = guard.as_mut() else {
            return;
        };
        let w = st.width_dip;
        let h = st.height_dip;
        let scale_k = h / 152.0;
        let Some(surf) = st.surface.as_mut() else {
            return;
        };
        let gpu = &st.gpu;
        let p = &st.palette;
        let fmt_md = gpu.fmt_heading_md();
        let fmt_sub = gpu.fmt_subheading();
        let fmt_meta = gpu.fmt_meta_center();

        let _ = surf.render(gpu, |ctx| {
            draw_window_shell(ctx, w, h, p, false);

            draw_text(
                ctx,
                "WinKit",
                &fmt_md,
                RectF::new(H_PAD, (16.0 * scale_k).round(), w - H_PAD * 2.0, (26.0 * scale_k).round()),
                p.text_primary,
            );

            draw_hairline_separator_inset(
                ctx,
                (50.0 * scale_k).round(),
                H_PAD * 2.0,
                w - H_PAD * 2.0,
                p,
            );

            draw_text(
                ctx,
                "程序已启动",
                &fmt_sub,
                RectF::new(H_PAD, (64.0 * scale_k).round(), w - H_PAD * 2.0, (24.0 * scale_k).round()),
                p.text_primary,
            );
            draw_text(
                ctx,
                "WinKit 正在系统后台常驻运行",
                &fmt_meta,
                RectF::new(H_PAD, (98.0 * scale_k).round(), w - H_PAD * 2.0, (20.0 * scale_k).round()),
                p.text_secondary,
            );
        });
    });
}

unsafe extern "system" fn already_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => paint_window(hwnd, render_already),
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 || vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                let can_close = ALREADY_STATE.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|g| {
                            g.as_ref()
                                .map(|st| st.shown_at.elapsed() >= Duration::from_millis(250))
                        })
                        .unwrap_or(true)
                });
                if can_close {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            begin_caption_drag_and_clamp(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let cur_sz = ALREADY_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|st| (st.width_dip, st.height_dip)))
            });
            if let Some((aw, ah)) = cur_sz
                && let Some((new_dpi, _, _)) =
                    apply_wm_dpichanged(hwnd, wparam, lparam, Some((aw, ah)))
            {
                let scale = new_dpi as f32 / 96.0;
                let pw = (aw * scale).round().max(1.0) as u32;
                let ph = (ah * scale).round().max(1.0) as u32;
                ALREADY_STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                        && let Some(surf) = st.surface.as_mut()
                    {
                        let _ = surf.ensure_sized(&st.gpu, pw, ph, new_dpi, RADIUS_WINDOW);
                    }
                });
                render_already();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            ALREADY_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(mut st) = guard.take()
                    && let Some(mut surf) = st.surface.take()
                {
                    surf.release_buffers(&st.gpu);
                }
            });
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
