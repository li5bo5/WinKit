//! 待办历史（回收站）窗口（默认 `320×440`，最小 `240×260`，`Topmost`，用完即毁；支持单项还原/彻底删除与清空二次确认）。

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, IDC_ARROW, IDC_SIZENWSE,
    LoadCursorW, SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetCursor, SetForegroundWindow,
    SetWindowPos, ShowWindow, WM_CAPTURECHANGED, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::domain::clipboard_policy::prune_expired_recycle_bin;
use crate::domain::model::{RecycleBinItem, parse_iso8601_epoch_nanos};
use crate::platform::theme_sys::ThemePalette;
use crate::platform::win_layer::{monitor_work_area_for_point_px, now_epoch_secs, record_step};
use crate::storage::jsonl::JsonLinesStorage;
use crate::ui::backdrop::apply_window_backdrop;
use crate::ui::gpu::{ContentTypography, SharedGpu};
use crate::ui::surface::WindowSurface;
use crate::ui::tokens::{EmptyGlyph, H_PAD, RADIUS_WINDOW, draw_icon_close, draw_icon_restore};
use crate::ui::widgets::{
    RectF, draw_card_interactive, draw_danger_pill_button, draw_empty_state,
    draw_hairline_separator, draw_icon_btn_bg, draw_resize_grip, draw_text, draw_thin_scrollbar,
    draw_window_shell,
};
use crate::ui::windows::window_shell::{
    ResizeSession, apply_wm_dpichanged, begin_caption_drag_and_clamp, center_rect_on_primary_px,
    confirm_native_yes_no, notify_storage_fault, paint_window, register_window_class,
    release_window_capture, set_window_capture, sync_window_dpi_size, track_mouse_leave,
};

const HIST_CLASS: PCWSTR = w!("WinKit_TodoHistoryWindow_v3");
const DEFAULT_W: f32 = 320.0;
const DEFAULT_H: f32 = 440.0;
const MIN_W: f32 = 240.0;
const MIN_H: f32 = 260.0;
const COUNT_H: f32 = 26.0;

fn footer_btn_h(m: &ContentTypography) -> f32 {
    m.settings_ctrl_h + 2.0
}

fn footer_h(m: &ContentTypography) -> f32 {
    footer_btn_h(m) + 24.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistCardBtn {
    Restore,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistPressed {
    Close,
    Clear,
    CardBtn(usize, HistCardBtn),
}

struct HistoryState {
    hwnd: HWND,
    dpi: u32,
    width_dip: f32,
    height_dip: f32,
    palette: ThemePalette,
    gpu: Rc<SharedGpu>,
    surface: Option<WindowSurface>,
    storage: Rc<JsonLinesStorage<RecycleBinItem>>,
    items: Vec<RecycleBinItem>,
    cached_heights: Vec<f32>,
    heights_dirty: bool,
    last_measured_key: (u32, u32),
    retention_days: i32,
    scroll_offset: f32,
    hovered_row: Option<usize>,
    hovered_card_btn: Option<HistCardBtn>,
    hovered_close: bool,
    hovered_clear: bool,
    pressed: Option<HistPressed>,
    resize: ResizeSession,
    on_restore: Rc<dyn Fn(RecycleBinItem) -> bool>,
}

thread_local! {
    static HIST_STATE: RefCell<Option<HistoryState>> = const { RefCell::new(None) };
    static HIST_REG: RefCell<bool> = const { RefCell::new(false) };
}

/// 打开或激活待办历史窗口，并按 `retention_days` 惰性清理过期记录。
pub fn show_todo_history_window(
    gpu: Rc<SharedGpu>,
    palette: ThemePalette,
    storage: Rc<JsonLinesStorage<RecycleBinItem>>,
    retention_days: i32,
    on_restore: Rc<dyn Fn(RecycleBinItem) -> bool>,
) {
    let existing = HIST_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            st.palette = palette;
            st.retention_days = retention_days;
            reload_and_prune_items(st);
            return Some(st.hwnd);
        }
        None
    });
    if let Some(hwnd) = existing {
        apply_window_backdrop(hwnd, palette.is_dark);
        render_history();
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }

    ensure_class_registered();

    let (work, p_scale) = monitor_work_area_for_point_px(POINT { x: 0, y: 0 });
    let max_h_dip = ((work.height() as f32 / p_scale.max(1.0)) - 32.0).max(MIN_H);
    let init_h_dip = DEFAULT_H.min(max_h_dip);
    let (x, y, w_px, h_px, init_dpi) = center_rect_on_primary_px(DEFAULT_W, init_h_dip);

    let hwnd = unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let Ok(h) = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            HIST_CLASS,
            w!("WinKit 待办历史"),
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

    let actual_dpi = sync_window_dpi_size(hwnd, DEFAULT_W, init_h_dip, init_dpi);
    let actual_scale = actual_dpi as f32 / 96.0;
    let phys_w = (DEFAULT_W * actual_scale).round().max(1.0) as u32;
    let phys_h = (init_h_dip * actual_scale).round().max(1.0) as u32;

    let mut surface = WindowSurface::new(&gpu, hwnd).ok();
    if let Some(surf) = surface.as_mut() {
        let _ = surf.ensure_sized(&gpu, phys_w, phys_h, actual_dpi, RADIUS_WINDOW);
    }

    let mut state = HistoryState {
        hwnd,
        dpi: actual_dpi,
        width_dip: DEFAULT_W,
        height_dip: init_h_dip,
        palette,
        gpu,
        surface,
        storage,
        items: Vec::new(),
        cached_heights: Vec::new(),
        heights_dirty: true,
        last_measured_key: (0, 0),
        retention_days,
        scroll_offset: 0.0,
        hovered_row: None,
        hovered_card_btn: None,
        hovered_close: false,
        hovered_clear: false,
        pressed: None,
        resize: ResizeSession::new(),
        on_restore,
    };
    reload_and_prune_items(&mut state);

    HIST_STATE.with(|cell| {
        *cell.borrow_mut() = Some(state);
    });

    apply_window_backdrop(hwnd, palette.is_dark);
    render_history();
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

/// 同步刷新已打开历史窗口的数据或主题。
pub fn refresh_todo_history_if_open(palette: Option<ThemePalette>) {
    let info = HIST_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            if let Some(p) = palette {
                st.palette = p;
            }
            let had_press = st.pressed.is_some();
            reload_and_prune_items(st);
            return Some((st.hwnd, st.palette.is_dark, had_press));
        }
        None
    });
    if let Some((hwnd, is_dark, had_press)) = info {
        if had_press {
            release_window_capture();
        }
        if palette.is_some() {
            apply_window_backdrop(hwnd, is_dark);
        }
        render_history();
    }
}

/// 关闭并销毁历史窗口。
pub fn close_todo_history_window() {
    let hwnd = HIST_STATE.with(|cell| cell.try_borrow().ok().and_then(|g| g.as_ref().map(|s| s.hwnd)));
    if let Some(hwnd) = hwnd {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn reload_and_prune_items(st: &mut HistoryState) {
    let mut loaded = st.storage.load().items;
    if st.storage.has_read_fault() {
        notify_storage_fault("recycle_bin.jsonl");
    }
    if prune_expired_recycle_bin(&mut loaded, now_epoch_secs(), st.retention_days) {
        let _ = st.storage.save(&loaded);
    }
    // 按 DeletedAt 纳秒时间戳倒序展示（兼容 v2 7 位小数秒、v3 3 位小数秒与不同时区偏移）
    loaded.sort_by(|a, b| {
        parse_iso8601_epoch_nanos(&b.deleted_at)
            .cmp(&parse_iso8601_epoch_nanos(&a.deleted_at))
            .then_with(|| b.deleted_at.cmp(&a.deleted_at))
    });
    st.items = loaded;
    st.heights_dirty = true;
    st.pressed = None;
    st.hovered_row = None;
    st.hovered_card_btn = None;
    clamp_scroll(st);
}

fn card_action_rects(card_rc: RectF) -> (RectF, RectF) {
    let del_rc = RectF::new(card_rc.right() - 28.0, card_rc.cy() - 11.0, 22.0, 22.0);
    let rest_rc = RectF::new(del_rc.x - 24.0, del_rc.y, 22.0, 22.0);
    (rest_rc, del_rc)
}

fn hit_test_history_row(
    st: &mut HistoryState,
    mx: f32,
    my: f32,
) -> (Option<usize>, Option<HistCardBtn>) {
    let m = st.gpu.content_metrics();
    let vp = list_viewport(st.width_dip, st.height_dip, &m);
    if !vp.contains(mx, my) {
        return (None, None);
    }
    ensure_card_heights(st);
    let mut y = vp.y - st.scroll_offset;
    for (i, &ch) in st.cached_heights.iter().enumerate() {
        let card_rc = RectF::new(H_PAD, y, st.width_dip - H_PAD * 2.0, ch);
        if card_rc.contains(mx, my) {
            let (rest_rc, del_rc) = card_action_rects(card_rc);
            let btn = if rest_rc.contains(mx, my) {
                Some(HistCardBtn::Restore)
            } else if del_rc.contains(mx, my) {
                Some(HistCardBtn::Delete)
            } else {
                None
            };
            return (Some(i), btn);
        }
        y += ch + 6.0;
    }
    (None, None)
}

fn sync_hover_from_cursor(st: &mut HistoryState) {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt).is_ok() && ScreenToClient(st.hwnd, &mut pt).as_bool() } {
        let scale = st.dpi as f32 / 96.0;
        let mx = pt.x as f32 / scale;
        let my = pt.y as f32 / scale;
        let (row, btn) = hit_test_history_row(st, mx, my);
        st.hovered_row = row;
        st.hovered_card_btn = btn;
    }
}

fn list_viewport(w_dip: f32, h_dip: f32, m: &ContentTypography) -> RectF {
    let fh = footer_h(m);
    RectF::new(
        0.0,
        m.title_bar_h + COUNT_H,
        w_dip,
        (h_dip - m.title_bar_h - COUNT_H - fh).max(40.0),
    )
}

fn close_btn_rect(w_dip: f32, title_h: f32) -> RectF {
    RectF::new(w_dip - H_PAD - 26.0, ((title_h - 26.0) * 0.5).round(), 26.0, 26.0)
}

fn clear_btn_rect(w_dip: f32, h_dip: f32, m: &ContentTypography) -> RectF {
    let fh = footer_h(m);
    let bw = (88.0 * (m.body_sm_font / 12.0)).round();
    let bh = footer_btn_h(m);
    RectF::new(w_dip - H_PAD - bw, h_dip - fh + ((fh - bh) * 0.5).round(), bw, bh)
}

fn ensure_card_heights(st: &mut HistoryState) {
    let text_w = (st.width_dip - H_PAD * 2.0 - 70.0).max(60.0);
    let m = st.gpu.content_metrics();
    let lh = m.todo_line_h;
    let key = (text_w.to_bits(), lh.to_bits());
    if !st.heights_dirty && st.cached_heights.len() == st.items.len() && st.last_measured_key == key
    {
        return;
    }
    let max_h = 3.0 * lh;
    let extra_h = (m.meta_font + 20.0).round();
    let fmt = st.gpu.fmt_todo_wrap();
    st.cached_heights.clear();
    st.cached_heights.reserve(st.items.len());
    for it in &st.items {
        let th = st
            .gpu
            .measure_text_height(&it.title, &fmt, text_w, max_h)
            .clamp(lh, max_h);
        st.cached_heights.push((th + extra_h).ceil());
    }
    st.last_measured_key = key;
    st.heights_dirty = false;
}

fn total_content_h(heights: &[f32]) -> f32 {
    heights.iter().map(|h| h + 6.0).sum()
}

fn clamp_scroll(st: &mut HistoryState) {
    ensure_card_heights(st);
    let m = st.gpu.content_metrics();
    let vp = list_viewport(st.width_dip, st.height_dip, &m);
    let max_s = (total_content_h(&st.cached_heights) - vp.h).max(0.0);
    st.scroll_offset = st.scroll_offset.clamp(0.0, max_s);
}

fn render_history() {
    HIST_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return;
        };
        let Some(st) = guard.as_mut() else {
            return;
        };
        ensure_card_heights(st);
        let m = st.gpu.content_metrics();
        let fh = footer_h(&m);
        let content_h = total_content_h(&st.cached_heights);
        let vp = list_viewport(st.width_dip, st.height_dip, &m);
        let close_rc = close_btn_rect(st.width_dip, m.title_bar_h);
        let clear_rc = clear_btn_rect(st.width_dip, st.height_dip, &m);

        let Some(surf) = st.surface.as_mut() else {
            return;
        };
        let gpu = &st.gpu;
        let p = &st.palette;
        let heights = &st.cached_heights;
        let items = &st.items;
        let hovered_row = st.hovered_row;
        let hovered_card_btn = st.hovered_card_btn;
        let hovered_close = st.hovered_close;
        let hovered_clear = st.hovered_clear;
        let pressed = st.pressed;
        let scroll_offset = st.scroll_offset;
        let w = st.width_dip;
        let h = st.height_dip;
        let count_text = format!("共 {} 条历史记录", items.len());

        let _ = surf.render(gpu, |ctx| {
            draw_window_shell(ctx, w, h, p, false);

            let fmt_title = gpu.fmt_title();
            let fmt_meta = gpu.fmt_meta();
            let fmt_todo = gpu.fmt_todo_wrap();
            let meta_reserve = (m.meta_font + 16.0).round();
            let meta_row_h = (m.meta_font + 4.0).round();

            draw_text(
                ctx,
                "待办历史",
                &fmt_title,
                RectF::new(H_PAD, 0.0, w - H_PAD * 2.0 - 34.0, m.title_bar_h),
                p.text_primary,
            );
            let close_prs = pressed == Some(HistPressed::Close) && hovered_close;
            draw_icon_btn_bg(ctx, close_rc, hovered_close, close_prs, true, p);
            draw_icon_close(
                ctx,
                &gpu.round_stroke,
                close_rc.cx(),
                close_rc.cy() + if close_prs { 0.5 } else { 0.0 },
                4.2,
                if hovered_close {
                    p.text_on_danger
                } else {
                    p.text_secondary
                },
            );
            draw_hairline_separator(ctx, m.title_bar_h - 1.0, w, p);

            draw_text(
                ctx,
                &count_text,
                &fmt_meta,
                RectF::new(H_PAD, m.title_bar_h, w - H_PAD * 2.0, COUNT_H),
                p.text_tertiary,
            );

            unsafe {
                ctx.PushAxisAlignedClip(&vp.to_d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }
            if items.is_empty() {
                draw_empty_state(
                    ctx,
                    gpu,
                    vp,
                    EmptyGlyph::History,
                    "暂无历史记录",
                    Some("已删除的待办会暂存于此便于还原"),
                    p,
                );
            } else {
                let mut y = vp.y - scroll_offset;
                for (i, item) in items.iter().enumerate() {
                    let ch = heights[i];
                    if y + ch >= vp.y && y <= vp.bottom() {
                        let card_rc = RectF::new(H_PAD, y, w - H_PAD * 2.0, ch);
                        let is_hov = hovered_row == Some(i);
                        let row_has_press = matches!(pressed, Some(HistPressed::CardBtn(r, _)) if r == i);
                        let show_actions = is_hov || row_has_press;
                        draw_card_interactive(ctx, card_rc, show_actions, p);

                        let text_w = card_rc.w - if show_actions { 70.0 } else { 24.0 };
                        draw_text(
                            ctx,
                            &item.title,
                            &fmt_todo,
                            RectF::new(
                                card_rc.x + 12.0,
                                card_rc.y + 7.0,
                                text_w.max(20.0),
                                (ch - meta_reserve).max(m.todo_line_h),
                            ),
                            p.text_primary,
                        );
                        draw_text(
                            ctx,
                            &item.formatted_time(),
                            &fmt_meta,
                            RectF::new(
                                card_rc.x + 12.0,
                                card_rc.bottom() - meta_row_h - 5.0,
                                (card_rc.w - 70.0).max(20.0),
                                meta_row_h,
                            ),
                            p.text_tertiary,
                        );

                        if show_actions {
                            let (rest_rc, del_rc) = card_action_rects(card_rc);
                            let rest_hov = is_hov && hovered_card_btn == Some(HistCardBtn::Restore);
                            let del_hov = is_hov && hovered_card_btn == Some(HistCardBtn::Delete);
                            let rest_prs =
                                pressed == Some(HistPressed::CardBtn(i, HistCardBtn::Restore))
                                    && rest_hov;
                            let del_prs =
                                pressed == Some(HistPressed::CardBtn(i, HistCardBtn::Delete))
                                    && del_hov;
                            draw_icon_btn_bg(ctx, rest_rc, rest_hov, rest_prs, false, p);
                            draw_icon_restore(
                                ctx,
                                &gpu.round_stroke,
                                rest_rc.cx(),
                                rest_rc.cy() + if rest_prs { 0.5 } else { 0.0 },
                                if rest_hov {
                                    p.accent_text
                                } else {
                                    p.text_secondary
                                },
                            );
                            draw_icon_btn_bg(ctx, del_rc, del_hov, del_prs, true, p);
                            draw_icon_close(
                                ctx,
                                &gpu.round_stroke,
                                del_rc.cx(),
                                del_rc.cy() + if del_prs { 0.5 } else { 0.0 },
                                3.6,
                                if del_hov {
                                    p.text_on_danger
                                } else {
                                    p.text_secondary
                                },
                            );
                        }
                    }
                    y += ch + 6.0;
                }
            }
            unsafe {
                ctx.PopAxisAlignedClip();
            }

            draw_thin_scrollbar(
                ctx,
                RectF::new(w - 8.0, vp.y, 7.0, vp.h),
                scroll_offset,
                content_h,
                0.85,
                p,
            );

            draw_hairline_separator(ctx, h - fh, w, p);
            let clear_prs = pressed == Some(HistPressed::Clear) && hovered_clear;
            draw_danger_pill_button(
                ctx,
                gpu,
                clear_rc,
                "清空历史",
                hovered_clear,
                clear_prs,
                items.is_empty(),
                p,
            );
            draw_resize_grip(ctx, gpu, w, h, p);
        });
    });
}

fn ensure_class_registered() {
    HIST_REG.with(|flag| {
        if *flag.borrow() {
            return;
        }
        register_window_class(HIST_CLASS, Some(hist_wnd_proc), false);
        *flag.borrow_mut() = true;
    });
}

unsafe extern "system" fn hist_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => paint_window(hwnd, render_history),
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as u16 as i16) as f32;
            HIST_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    st.scroll_offset -= delta * 0.35;
                    clamp_scroll(st);
                    sync_hover_from_cursor(st);
                }
            });
            render_history();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            track_mouse_leave(hwnd);

            let mut resize_op: Option<(i32, i32)> = None;
            let mut cursor_resize = false;
            let mut need_draw = false;

            HIST_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return;
                };
                let Some(st) = guard.as_mut() else {
                    return;
                };
                let scale = st.dpi as f32 / 96.0;
                if let Some((nw, nh, pw, ph)) = st.resize.compute_clamped(hwnd, st.dpi, MIN_W, MIN_H)
                {
                    st.width_dip = nw;
                    st.height_dip = nh;
                    clamp_scroll(st);
                    if let Some(surf) = st.surface.as_mut() {
                        let _ = surf.ensure_sized(&st.gpu, pw as u32, ph as u32, st.dpi, RADIUS_WINDOW);
                    }
                    resize_op = Some((pw, ph));
                    cursor_resize = true;
                    need_draw = true;
                    return;
                }

                let mx = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                let grip = RectF::new(st.width_dip - 14.0, st.height_dip - 14.0, 14.0, 14.0);
                cursor_resize = st.pressed.is_none() && grip.contains(mx, my);

                let m = st.gpu.content_metrics();
                let new_close = close_btn_rect(st.width_dip, m.title_bar_h).contains(mx, my);
                let new_clear = clear_btn_rect(st.width_dip, st.height_dip, &m).contains(mx, my);
                let (new_row, new_btn) = hit_test_history_row(st, mx, my);
                if new_close != st.hovered_close
                    || new_clear != st.hovered_clear
                    || new_row != st.hovered_row
                    || new_btn != st.hovered_card_btn
                {
                    st.hovered_close = new_close;
                    st.hovered_clear = new_clear;
                    st.hovered_row = new_row;
                    st.hovered_card_btn = new_btn;
                    need_draw = true;
                }
            });

            if let Some((pw, ph)) = resize_op {
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        0,
                        0,
                        pw,
                        ph,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE,
                    );
                }
            }
            unsafe {
                let cur = LoadCursorW(None, if cursor_resize { IDC_SIZENWSE } else { IDC_ARROW })
                    .unwrap_or_default();
                SetCursor(Some(cur));
            }
            if need_draw {
                render_history();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            HIST_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    st.hovered_row = None;
                    st.hovered_card_btn = None;
                    st.hovered_close = false;
                    st.hovered_clear = false;
                }
            });
            render_history();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            enum DownAction {
                None,
                CapturePressed,
                DragWindow,
                StartResize,
            }
            let action = HIST_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return DownAction::None;
                };
                let Some(st) = guard.as_mut() else {
                    return DownAction::None;
                };
                let scale = st.dpi as f32 / 96.0;
                let mx = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;

                let m = st.gpu.content_metrics();
                if close_btn_rect(st.width_dip, m.title_bar_h).contains(mx, my) {
                    st.hovered_close = true;
                    st.pressed = Some(HistPressed::Close);
                    return DownAction::CapturePressed;
                }
                let grip = RectF::new(st.width_dip - 14.0, st.height_dip - 14.0, 14.0, 14.0);
                if grip.contains(mx, my) {
                    st.resize.begin(st.width_dip, st.height_dip);
                    return DownAction::StartResize;
                }
                if clear_btn_rect(st.width_dip, st.height_dip, &m).contains(mx, my)
                    && !st.items.is_empty()
                {
                    st.hovered_clear = true;
                    st.pressed = Some(HistPressed::Clear);
                    return DownAction::CapturePressed;
                }
                let (hit_row, hit_btn) = hit_test_history_row(st, mx, my);
                if let Some(row) = hit_row
                    && row < st.items.len()
                    && let Some(btn) = hit_btn
                {
                    st.hovered_row = Some(row);
                    st.hovered_card_btn = Some(btn);
                    st.pressed = Some(HistPressed::CardBtn(row, btn));
                    return DownAction::CapturePressed;
                }
                if my <= m.title_bar_h {
                    return DownAction::DragWindow;
                }
                DownAction::None
            });

            match action {
                DownAction::CapturePressed => {
                    set_window_capture(hwnd);
                    render_history();
                }
                DownAction::StartResize => set_window_capture(hwnd),
                DownAction::DragWindow => begin_caption_drag_and_clamp(hwnd),
                DownAction::None => {}
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            enum ClickAction {
                None,
                Redraw,
                FaultReadonly,
                Close,
                Restore(Rc<dyn Fn(RecycleBinItem) -> bool>, RecycleBinItem, f32, f32),
                DeleteOne(Rc<JsonLinesStorage<RecycleBinItem>>, Vec<RecycleBinItem>),
                ConfirmClear,
            }
            let (release_cap, action) = HIST_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return (false, ClickAction::None);
                };
                let Some(st) = guard.as_mut() else {
                    return (false, ClickAction::None);
                };
                if let Some(pressed) = st.pressed.take() {
                    let scale = st.dpi as f32 / 96.0;
                    let mx = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                    let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                    let m = st.gpu.content_metrics();
                    let act = match pressed {
                        HistPressed::Close
                            if close_btn_rect(st.width_dip, m.title_bar_h).contains(mx, my) =>
                        {
                            ClickAction::Close
                        }
                        HistPressed::Clear
                            if clear_btn_rect(st.width_dip, st.height_dip, &m).contains(mx, my)
                                && !st.items.is_empty() =>
                        {
                            if st.storage.has_read_fault() {
                                ClickAction::FaultReadonly
                            } else {
                                ClickAction::ConfirmClear
                            }
                        }
                        HistPressed::CardBtn(row, btn) => {
                            let (hr, hb) = hit_test_history_row(st, mx, my);
                            if hr == Some(row) && hb == Some(btn) && row < st.items.len() {
                                match btn {
                                    HistCardBtn::Restore => {
                                        if st.storage.has_read_fault() {
                                            ClickAction::FaultReadonly
                                        } else {
                                            ClickAction::Restore(
                                                Rc::clone(&st.on_restore),
                                                st.items[row].clone(),
                                                mx,
                                                my,
                                            )
                                        }
                                    }
                                    HistCardBtn::Delete => {
                                        if st.storage.has_read_fault() {
                                            ClickAction::FaultReadonly
                                        } else {
                                            st.items.remove(row);
                                            st.heights_dirty = true;
                                            clamp_scroll(st);
                                            let (next_row, next_btn) =
                                                hit_test_history_row(st, mx, my);
                                            st.hovered_row = next_row;
                                            st.hovered_card_btn = next_btn;
                                            ClickAction::DeleteOne(
                                                Rc::clone(&st.storage),
                                                st.items.clone(),
                                            )
                                        }
                                    }
                                }
                            } else {
                                ClickAction::Redraw
                            }
                        }
                        _ => ClickAction::Redraw,
                    };
                    return (true, act);
                }
                (st.resize.finish(), ClickAction::None)
            });
            if release_cap {
                release_window_capture();
            }
            match action {
                ClickAction::Redraw => render_history(),
                ClickAction::FaultReadonly => {
                    render_history();
                    notify_storage_fault("recycle_bin.jsonl");
                }
                ClickAction::Close => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
                ClickAction::Restore(cb, item, mx, my) => {
                    // 先确保待办主窗写盘成功，再从回收站移除并落盘，防止目标故障时双边丢失
                    let target_id = item.id.clone();
                    if cb(item) {
                        let save_job = HIST_STATE.with(|cell| {
                            let Ok(mut guard) = cell.try_borrow_mut() else {
                                return None;
                            };
                            let st = guard.as_mut()?;
                            if let Some(pos) = st.items.iter().position(|it| it.id == target_id) {
                                st.items.remove(pos);
                                st.heights_dirty = true;
                                clamp_scroll(st);
                                let (next_row, next_btn) = hit_test_history_row(st, mx, my);
                                st.hovered_row = next_row;
                                st.hovered_card_btn = next_btn;
                            }
                            Some((Rc::clone(&st.storage), st.items.clone()))
                        });
                        if let Some((storage, snap)) = save_job {
                            let _ = storage.save(&snap);
                        }
                    }
                    render_history();
                }
                ClickAction::DeleteOne(storage, snap) => {
                    let _ = storage.save(&snap);
                    record_step("TodoHistory", "已单项彻底删除回收站记录");
                    render_history();
                }
                ClickAction::ConfirmClear => {
                    render_history();
                    // 严禁在 RefCell 借用期内弹原生确认框，借用释放后再二次确认
                    if confirm_native_yes_no(
                        hwnd,
                        "清空待办历史",
                        "确定要永久清空全部待办历史记录吗？此操作不可撤销。",
                    ) {
                        let save_job = HIST_STATE.with(|cell| {
                            let Ok(mut guard) = cell.try_borrow_mut() else {
                                return None;
                            };
                            let st = guard.as_mut()?;
                            st.items.clear();
                            st.cached_heights.clear();
                            st.heights_dirty = false;
                            st.scroll_offset = 0.0;
                            st.hovered_row = None;
                            st.hovered_card_btn = None;
                            Some(Rc::clone(&st.storage))
                        });
                        if let Some(storage) = save_job {
                            let _ = storage.save(&[]);
                            record_step("TodoHistory", "用户确认清空全部待办历史");
                            render_history();
                        }
                    }
                }
                ClickAction::None => {}
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let need_draw = HIST_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    st.resize.finish();
                    return st.pressed.take().is_some();
                }
                false
            });
            if need_draw {
                render_history();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let cur_size = HIST_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|st| (st.width_dip, st.height_dip)))
            });
            if let Some((w_dip, h_dip)) = cur_size
                && let Some((new_dpi, _, _)) =
                    apply_wm_dpichanged(hwnd, wparam, lparam, Some((w_dip, h_dip)))
            {
                let s = new_dpi as f32 / 96.0;
                let pw = (w_dip * s).round().max(1.0) as u32;
                let ph = (h_dip * s).round().max(1.0) as u32;
                HIST_STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                    {
                        st.dpi = new_dpi;
                        if let Some(surf) = st.surface.as_mut() {
                            let _ = surf.ensure_sized(&st.gpu, pw, ph, new_dpi, RADIUS_WINDOW);
                        }
                    }
                });
                render_history();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            HIST_STATE.with(|cell| {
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
