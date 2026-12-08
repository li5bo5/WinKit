//! 关于窗口（`280 × 175`，`Topmost`，居中，全窗可拖，`Esc`/失焦关闭，用完即毁）。

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, IDC_ARROW, IDC_HAND, LoadCursorW, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetCursor, SetForegroundWindow, SetWindowPos,
    ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_MOUSEMOVE, WM_PAINT, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};
use windows_numerics::Vector2;

use crate::platform::theme_sys::ThemePalette;
use crate::ui::backdrop::apply_window_backdrop;
use crate::ui::gpu::SharedGpu;
use crate::ui::surface::WindowSurface;
use crate::ui::tokens::{H_PAD, RADIUS_WINDOW};
use crate::ui::widgets::{RectF, draw_card, draw_card_divider, draw_text, draw_window_shell};
use crate::ui::windows::window_shell::{
    apply_wm_dpichanged, begin_caption_drag_and_clamp, center_rect_on_primary_px, paint_window,
    register_window_class, sync_window_dpi_size, track_mouse_leave,
};

const ABOUT_CLASS: PCWSTR = w!("WinKit_AboutWindow_v3");
const ABOUT_REPO_URL: &str = "github.com/li5bo5/WinKit";
const INACTIVE_GRACE_MS: u64 = 250;

struct AboutState {
    hwnd: HWND,
    dpi: u32,
    width_dip: f32,
    height_dip: f32,
    palette: ThemePalette,
    gpu: Rc<SharedGpu>,
    surface: Option<WindowSurface>,
    link_rect: RectF,
    link_hovered: bool,
    opened_at: Instant,
}

thread_local! {
    static ABOUT_STATE: RefCell<Option<AboutState>> = const { RefCell::new(None) };
    static ABOUT_CLASS_REG: RefCell<bool> = const { RefCell::new(false) };
}

/// 打开或激活“关于 WinKit”弹窗（单实例，用完即毁）。
pub fn show_about_window(gpu: Rc<SharedGpu>, palette: ThemePalette) {
    // 若已打开，更新主题并置前激活
    let existing = ABOUT_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            st.palette = palette;
            st.opened_at = Instant::now();
            return Some(st.hwnd);
        }
        None
    });
    if let Some(hwnd) = existing {
        apply_window_backdrop(hwnd, palette.is_dark);
        render_about();
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }

    ensure_class_registered();

    let m = gpu.content_metrics();
    let init_w = m.about_w;
    let init_h = m.about_h;
    let (x, y, w_px, h_px, init_dpi) = center_rect_on_primary_px(init_w, init_h);
    let hwnd = unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let Ok(h) = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            ABOUT_CLASS,
            w!("关于 WinKit"),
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

    let actual_dpi = sync_window_dpi_size(hwnd, init_w, init_h, init_dpi);
    let scale = actual_dpi as f32 / 96.0;
    let phys_w = (init_w * scale).round().max(1.0) as u32;
    let phys_h = (init_h * scale).round().max(1.0) as u32;

    let mut surface = WindowSurface::new(&gpu, hwnd).ok();
    if let Some(surf) = surface.as_mut() {
        let _ = surf.ensure_sized(&gpu, phys_w, phys_h, actual_dpi, RADIUS_WINDOW);
    }

    let link_rect = RectF::new(105.0, 77.0, 150.0, 20.0);
    ABOUT_STATE.with(|cell| {
        *cell.borrow_mut() = Some(AboutState {
            hwnd,
            dpi: actual_dpi,
            width_dip: init_w,
            height_dip: init_h,
            palette,
            gpu,
            surface,
            link_rect,
            link_hovered: false,
            opened_at: Instant::now(),
        });
    });

    apply_window_backdrop(hwnd, palette.is_dark);
    render_about();
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

/// 同步刷新已打开关于窗口的主题色板与全局字号尺寸。
pub fn update_about_theme(palette: ThemePalette) {
    let info = ABOUT_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            st.palette = palette;
            let m = st.gpu.content_metrics();
            let size_changed =
                (m.about_w - st.width_dip).abs() >= 0.5 || (m.about_h - st.height_dip).abs() >= 0.5;
            st.width_dip = m.about_w;
            st.height_dip = m.about_h;
            let scale = st.dpi as f32 / 96.0;
            let pw = (st.width_dip * scale).round().max(1.0) as u32;
            let ph = (st.height_dip * scale).round().max(1.0) as u32;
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
        render_about();
    }
}

/// 主动关闭并销毁关于窗口。
pub fn close_about_window() {
    let hwnd = ABOUT_STATE.with(|cell| cell.try_borrow().ok().and_then(|g| g.as_ref().map(|s| s.hwnd)));
    if let Some(hwnd) = hwnd {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn ensure_class_registered() {
    ABOUT_CLASS_REG.with(|flag| {
        if *flag.borrow() {
            return;
        }
        register_window_class(ABOUT_CLASS, Some(about_wnd_proc), false);
        *flag.borrow_mut() = true;
    });
}

fn compute_about_card_columns(
    gpu: &SharedGpu,
    fmt_sm: &windows::Win32::Graphics::DirectWrite::IDWriteTextFormat,
    card_x: f32,
    card_w: f32,
    pad_x: f32,
) -> (f32, f32, f32, f32, f32) {
    let label_x = card_x + pad_x;
    let label_w = gpu
        .measure_text_width("项目仓库", fmt_sm)
        .max(gpu.measure_text_width("开源协议", fmt_sm))
        .ceil()
        .max(48.0)
        + 2.0;
    let val_x = label_x + label_w + 8.0;
    let val_right = card_x + card_w - pad_x;
    let val_max_w = (val_right - val_x).max(60.0);
    (label_x, label_w, val_x, val_right, val_max_w)
}

fn render_about() {
    ABOUT_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return;
        };
        let Some(st) = guard.as_mut() else {
            return;
        };
        let w = st.width_dip;
        let h = st.height_dip;
        let hovered = st.link_hovered;
        let version_str = format!(
            "v{}",
            crate::domain::model::format_display_version(env!("CARGO_PKG_VERSION"))
        );

        let fmt_lg = st.gpu.fmt_heading_lg();
        let fmt_sm = st.gpu.fmt_body_sm();
        let fmt_sm_right = st.gpu.fmt_body_sm_right();
        let fmt_meta_center = st.gpu.fmt_meta_center();

        let scale_k = h / 190.0;
        let w_brand = st.gpu.measure_text_width("WinKit", &fmt_lg).ceil();
        let w_ver = st.gpu.measure_text_width(&version_str, &fmt_meta_center).ceil();
        let badge_w = (w_ver + 12.0).max(34.0);
        let badge_h = (18.0 * scale_k).round().max(17.0);
        let gap = 8.0;
        let start_x = ((w - (w_brand + gap + badge_w)) * 0.5).max(H_PAD);
        let title_y = (14.0 * scale_k).round();
        let title_h = (28.0 * scale_k).round();
        let badge_rc = RectF::new(
            start_x + w_brand + gap,
            title_y + ((title_h - badge_h) * 0.5).round() + 1.0,
            badge_w,
            badge_h,
        );

        let card_x = H_PAD;
        let card_w = w - H_PAD * 2.0;
        let pad_x = 12.0;
        let row_h = (28.0 * scale_k).round().max(24.0);
        let card_pad_y = (4.0 * scale_k).round().max(3.0);
        let card_y = (50.0 * scale_k).round();
        let card_h = row_h * 3.0 + card_pad_y * 2.0;
        let card_rc = RectF::new(card_x, card_y, card_w, card_h);

        let (label_x, label_w, val_x, val_right, val_max_w) =
            compute_about_card_columns(&st.gpu, &fmt_sm, card_x, card_w, pad_x);
        let y1 = card_y + card_pad_y;
        let y2 = y1 + row_h;
        let y3 = y2 + row_h;

        let url_text = ABOUT_REPO_URL;
        let link_w = st
            .gpu
            .measure_text_width(url_text, &fmt_sm)
            .ceil()
            .min(val_max_w);
        let link_x = (val_right - link_w).max(val_x);
        let computed_link_rect = RectF::new(link_x, y2, (val_right - link_x).max(1.0), row_h);
        st.link_rect = computed_link_rect;

        let Some(surf) = st.surface.as_mut() else {
            return;
        };
        let gpu = &st.gpu;
        let p = &st.palette;

        let _ = surf.render(gpu, |ctx| {
            draw_window_shell(ctx, w, h, p, false);

            // 顶部：WinKit + 圆角版本徽章垂直居中对齐
            draw_text(
                ctx,
                "WinKit",
                &fmt_lg,
                RectF::new(start_x, title_y, w_brand + 4.0, title_h),
                p.text_primary,
            );
            unsafe {
                let fill_rr = D2D1_ROUNDED_RECT {
                    rect: badge_rc.to_d2d(),
                    radiusX: badge_h * 0.5,
                    radiusY: badge_h * 0.5,
                };
                if let Ok(bg) = ctx.CreateSolidColorBrush(&p.control_bg, None) {
                    ctx.FillRoundedRectangle(&fill_rr, &bg);
                }
                let stroke_rr = D2D1_ROUNDED_RECT {
                    rect: badge_rc.inset(0.5, 0.5).to_d2d(),
                    radiusX: (badge_h * 0.5 - 0.5).max(1.0),
                    radiusY: (badge_h * 0.5 - 0.5).max(1.0),
                };
                if let Ok(bd) = ctx.CreateSolidColorBrush(&p.control_border, None) {
                    ctx.DrawRoundedRectangle(&stroke_rr, &bd, 1.0, None);
                }
            }
            draw_text(ctx, &version_str, &fmt_meta_center, badge_rc, p.accent_text);

            // 中部 Win11 原生属性卡（左标签 + 右数值 + 极淡行间微分隔线）
            draw_card(ctx, card_rc, p);
            draw_text(ctx, "作者", &fmt_sm, RectF::new(label_x, y1, label_w, row_h), p.text_secondary);
            draw_text(ctx, "li5bo5", &fmt_sm_right, RectF::new(val_x, y1, val_max_w, row_h), p.text_primary);
            draw_card_divider(ctx, y2, label_x, val_right, p);

            draw_text(ctx, "项目仓库", &fmt_sm, RectF::new(label_x, y2, label_w, row_h), p.text_secondary);
            let link_col = if hovered {
                p.brand_hover
            } else {
                p.accent_text
            };
            draw_text(ctx, url_text, &fmt_sm_right, RectF::new(val_x, y2, val_max_w, row_h), link_col);
            unsafe {
                if let Ok(b) = ctx.CreateSolidColorBrush(&link_col, None) {
                    let line_y = (computed_link_rect.y + row_h * 0.78).floor() + 0.5;
                    ctx.DrawLine(
                        Vector2 { X: computed_link_rect.x, Y: line_y },
                        Vector2 { X: computed_link_rect.right(), Y: line_y },
                        &b,
                        1.0,
                        None,
                    );
                }
            }
            draw_card_divider(ctx, y3, label_x, val_right, p);

            draw_text(ctx, "开源协议", &fmt_sm, RectF::new(label_x, y3, label_w, row_h), p.text_secondary);
            draw_text(ctx, "AGPL-3.0", &fmt_sm_right, RectF::new(val_x, y3, val_max_w, row_h), p.text_primary);

            // 底部版权信息
            draw_text(
                ctx,
                "© 2026 li5bo5. All Rights Reserved.",
                &fmt_meta_center,
                RectF::new(H_PAD, (h - 29.0 * scale_k).round(), w - H_PAD * 2.0, (18.0 * scale_k).round()),
                p.text_tertiary,
            );
        });
    });
}

unsafe extern "system" fn about_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => paint_window(hwnd, render_about),
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let state = (wparam.0 & 0xFFFF) as u32;
            if state == WA_INACTIVE {
                let can_close = ABOUT_STATE.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|g| {
                            g.as_ref()
                                .map(|st| st.opened_at.elapsed() >= Duration::from_millis(INACTIVE_GRACE_MS))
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
        WM_MOUSEMOVE => {
            track_mouse_leave(hwnd);
            let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
            let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let (changed, over_link) = ABOUT_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return (false, false);
                };
                let Some(st) = guard.as_mut() else {
                    return (false, false);
                };
                let scale = st.dpi as f32 / 96.0;
                let over = st.link_rect.contains(x_px / scale, y_px / scale);
                let changed = st.link_hovered != over;
                st.link_hovered = over;
                (changed, over)
            });
            unsafe {
                let cur = LoadCursorW(None, if over_link { IDC_HAND } else { IDC_ARROW })
                    .unwrap_or_default();
                SetCursor(Some(cur));
            }
            if changed {
                render_about();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let changed = ABOUT_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                let was = st.link_hovered;
                st.link_hovered = false;
                was
            });
            if changed {
                render_about();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
            let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let over_link = ABOUT_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| {
                        g.as_ref().map(|st| {
                            let s = st.dpi as f32 / 96.0;
                            st.link_rect.contains(x_px / s, y_px / s)
                        })
                    })
                    .unwrap_or(false)
            });
            if over_link {
                unsafe {
                    let _ = ShellExecuteW(
                        Some(hwnd),
                        w!("open"),
                        w!("https://github.com/li5bo5/WinKit"),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        SW_SHOW,
                    );
                }
            } else {
                begin_caption_drag_and_clamp(hwnd);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let cur_sz = ABOUT_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|st| (st.width_dip, st.height_dip)))
            });
            if let Some((aw, ah)) = cur_sz
                && let Some((new_dpi, _, _)) =
                    apply_wm_dpichanged(hwnd, wparam, lparam, Some((aw, ah)))
            {
                let scale = new_dpi as f32 / 96.0;
                let w_px = (aw * scale).round().max(1.0) as u32;
                let h_px = (ah * scale).round().max(1.0) as u32;
                ABOUT_STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                    {
                        st.dpi = new_dpi;
                        if let Some(surf) = st.surface.as_mut() {
                            let _ = surf.ensure_sized(&st.gpu, w_px, h_px, new_dpi, RADIUS_WINDOW);
                        }
                    }
                });
                render_about();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            ABOUT_STATE.with(|cell| {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::model::{
        FONT_SIZE_EXTRA_LARGE, FONT_SIZE_LARGE, FONT_SIZE_SMALL, FONT_SIZE_STANDARD,
    };
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

    #[test]
    fn repo_url_fits_without_clipping_across_all_font_presets() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let gpu = SharedGpu::new_warp().expect("WARP SharedGpu 初始化失败");
        for sz in [
            FONT_SIZE_SMALL,
            FONT_SIZE_STANDARD,
            FONT_SIZE_LARGE,
            FONT_SIZE_EXTRA_LARGE,
        ] {
            let _ = gpu.set_content_font_size(sz);
            let m = gpu.content_metrics();
            let fmt_sm = gpu.fmt_body_sm();
            let card_w = m.about_w - H_PAD * 2.0;
            let (_, _, _, _, val_max_w) =
                compute_about_card_columns(&gpu, &fmt_sm, H_PAD, card_w, 12.0);
            let url_w = gpu.measure_text_width(ABOUT_REPO_URL, &fmt_sm).ceil();
            assert!(
                url_w <= val_max_w,
                "font preset {sz}: url width {url_w} exceeds val_max_w {val_max_w}"
            );
        }
    }
}
