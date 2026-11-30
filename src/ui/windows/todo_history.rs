//! 待办历史（回收站）窗口（默认 `320×440`，最小 `240×260`，`Topmost`，用完即毁；支持单项还原/彻底删除与清空二次确认）。

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, IDC_ARROW, IDC_SIZENWSE, LoadCursorW, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetCursor, SetForegroundWindow, SetWindowPos,
    ShowWindow, WM_CAPTURECHANGED, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::domain::clipboard_policy::prune_expired_recycle_bin;
use crate::domain::model::{RecycleBinItem, parse_iso8601_epoch_nanos};
use crate::platform::theme_sys::ThemePalette;
use crate::platform::win_layer::{now_epoch_secs, record_step};
use crate::storage::jsonl::JsonLinesStorage;
use crate::ui::backdrop::apply_window_backdrop;
use crate::ui::gpu::SharedGpu;
use crate::ui::surface::WindowSurface;
use crate::ui::tokens::{H_PAD, RADIUS_WINDOW, draw_icon_close, draw_icon_restore};
use crate::ui::widgets::{
    RectF, draw_card, draw_icon_btn_bg, draw_pill_button, draw_resize_grip, draw_text,
    draw_thin_scrollbar, draw_window_shell,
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
const TITLE_H: f32 = 40.0;
const COUNT_H: f32 = 22.0;
const FOOTER_H: f32 = 46.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistCardBtn {
    Restore,
    Delete,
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
    retention_days: i32,
    scroll_offset: f32,
    hovered_row: Option<usize>,
    hovered_card_btn: Option<HistCardBtn>,
    hovered_close: bool,
    hovered_clear: bool,
    resize: ResizeSession,
    on_restore: Rc<dyn Fn(RecycleBinItem)>,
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
    on_restore: Rc<dyn Fn(RecycleBinItem)>,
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

    let (x, y, w_px, h_px, init_dpi) = center_rect_on_primary_px(DEFAULT_W, DEFAULT_H);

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

    let actual_dpi = sync_window_dpi_size(hwnd, DEFAULT_W, DEFAULT_H, init_dpi);
    let actual_scale = actual_dpi as f32 / 96.0;
    let phys_w = (DEFAULT_W * actual_scale).round().max(1.0) as u32;
    let phys_h = (DEFAULT_H * actual_scale).round().max(1.0) as u32;

    let mut surface = WindowSurface::new(&gpu, hwnd).ok();
    if let Some(surf) = surface.as_mut() {
        let _ = surf.ensure_sized(&gpu, phys_w, phys_h, actual_dpi, RADIUS_WINDOW);
    }

    let mut state = HistoryState {
        hwnd,
        dpi: actual_dpi,
        width_dip: DEFAULT_W,
        height_dip: DEFAULT_H,
        palette,
        gpu,
        surface,
        storage,
        items: Vec::new(),
        retention_days,
        scroll_offset: 0.0,
        hovered_row: None,
        hovered_card_btn: None,
        hovered_close: false,
        hovered_clear: false,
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
    let hwnd = HIST_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            if let Some(p) = palette {
                st.palette = p;
            }
            reload_and_prune_items(st);
            return Some((st.hwnd, st.palette.is_dark));
        }
        None
    });
    if let Some((hwnd, is_dark)) = hwnd {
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
    clamp_scroll(st);
}

fn card_action_rects(card_rc: RectF) -> (RectF, RectF) {
    let del_rc = RectF::new(card_rc.right() - 28.0, card_rc.cy() - 11.0, 22.0, 22.0);
    let rest_rc = RectF::new(del_rc.x - 24.0, del_rc.y, 22.0, 22.0);
    (rest_rc, del_rc)
}

fn hit_test_history_row(st: &HistoryState, mx: f32, my: f32) -> (Option<usize>, Option<HistCardBtn>) {
    let vp = list_viewport(st.width_dip, st.height_dip);
    if !vp.contains(mx, my) {
        return (None, None);
    }
    let heights = card_heights(st);
    let mut y = vp.y - st.scroll_offset;
    for (i, &ch) in heights.iter().enumerate() {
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

fn list_viewport(w_dip: f32, h_dip: f32) -> RectF {
    RectF::new(
        0.0,
        TITLE_H + COUNT_H,
        w_dip,
        (h_dip - TITLE_H - COUNT_H - FOOTER_H).max(40.0),
    )
}

fn close_btn_rect(w_dip: f32) -> RectF {
    RectF::new(w_dip - H_PAD - 26.0, 7.0, 26.0, 26.0)
}

fn clear_btn_rect(w_dip: f32, h_dip: f32) -> RectF {
    RectF::new(w_dip - H_PAD - 80.0, h_dip - FOOTER_H + 10.0, 80.0, 26.0)
}

fn card_heights(st: &HistoryState) -> Vec<f32> {
    let text_w = (st.width_dip - H_PAD * 2.0 - 66.0).max(60.0);
    let m = st.gpu.content_metrics();
    let lh = m.todo_line_h;
    let max_h = 3.0 * lh;
    let extra_h = (m.meta_font + 18.0).round();
    let fmt = st.gpu.fmt_todo_wrap();
    st.items
        .iter()
        .map(|it| {
            let th = st
                .gpu
                .measure_text_height(&it.title, &fmt, text_w, max_h)
                .clamp(lh, max_h);
            (th + extra_h).ceil()
        })
        .collect()
}

fn total_content_h(heights: &[f32]) -> f32 {
    heights.iter().map(|h| h + 6.0).sum()
}

fn clamp_scroll(st: &mut HistoryState) {
    let vp = list_viewport(st.width_dip, st.height_dip);
    let heights = card_heights(st);
    let max_s = (total_content_h(&heights) - vp.h).max(0.0);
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
        let heights = card_heights(st);
        let content_h = total_content_h(&heights);
        let vp = list_viewport(st.width_dip, st.height_dip);
        let close_rc = close_btn_rect(st.width_dip);
        let clear_rc = clear_btn_rect(st.width_dip, st.height_dip);

        let Some(surf) = st.surface.as_mut() else {
            return;
        };
        let gpu = &st.gpu;
        let p = &st.palette;
        let w = st.width_dip;
        let h = st.height_dip;
        let count_text = format!("共 {} 条历史记录", st.items.len());

        let _ = surf.render(gpu, |ctx| {
            draw_window_shell(ctx, w, h, p, false);

            let m = gpu.content_metrics();
            let fmt_title = gpu.fmt_content_title();
            let fmt_meta = gpu.fmt_content_meta();
            let fmt_meta_center = gpu.fmt_content_meta_center();
            let meta_reserve = (m.meta_font + 14.0).round();
            let meta_row_h = (m.meta_font + 4.0).round();

            draw_text(
                ctx,
                "待办历史",
                &fmt_title,
                RectF::new(H_PAD, 0.0, w - H_PAD * 2.0 - 34.0, TITLE_H),
                p.text_primary,
            );
            draw_icon_btn_bg(ctx, close_rc, st.hovered_close, true, p);
            draw_icon_close(
                ctx,
                &gpu.round_stroke,
                close_rc.cx(),
                close_rc.cy(),
                4.2,
                if st.hovered_close {
                    p.text_on_brand
                } else {
                    p.text_secondary
                },
            );

            draw_text(
                ctx,
                &count_text,
                &fmt_meta,
                RectF::new(H_PAD, TITLE_H, w - H_PAD * 2.0, COUNT_H),
                p.text_tertiary,
            );

            unsafe {
                ctx.PushAxisAlignedClip(&vp.to_d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }
            if st.items.is_empty() {
                draw_text(
                    ctx,
                    "暂无历史记录",
                    &fmt_meta_center,
                    RectF::new(H_PAD, vp.y + vp.h * 0.38, w - H_PAD * 2.0, 24.0),
                    p.text_tertiary,
                );
            } else {
                let mut y = vp.y - st.scroll_offset;
                for (i, item) in st.items.iter().enumerate() {
                    let ch = heights[i];
                    if y + ch >= vp.y && y <= vp.bottom() {
                        let card_rc = RectF::new(H_PAD, y, w - H_PAD * 2.0, ch);
                        draw_card(ctx, card_rc, p);

                        let is_hov = st.hovered_row == Some(i);
                        let text_w = card_rc.w - if is_hov { 66.0 } else { 20.0 };
                        let fmt_todo = gpu.fmt_todo_wrap();
                        draw_text(
                            ctx,
                            &item.title,
                            &fmt_todo,
                            RectF::new(card_rc.x + 10.0, card_rc.y + 6.0, text_w.max(20.0), (ch - meta_reserve).max(m.todo_line_h)),
                            p.text_primary,
                        );
                        draw_text(
                            ctx,
                            &item.formatted_time(),
                            &fmt_meta,
                            RectF::new(card_rc.x + 10.0, card_rc.bottom() - meta_row_h - 4.0, (card_rc.w - 66.0).max(20.0), meta_row_h),
                            p.text_tertiary,
                        );

                        if is_hov {
                            let (rest_rc, del_rc) = card_action_rects(card_rc);
                            let rest_hov = st.hovered_card_btn == Some(HistCardBtn::Restore);
                            let del_hov = st.hovered_card_btn == Some(HistCardBtn::Delete);
                            draw_icon_btn_bg(ctx, rest_rc, rest_hov, false, p);
                            draw_icon_restore(
                                ctx,
                                &gpu.round_stroke,
                                rest_rc.cx(),
                                rest_rc.cy(),
                                if rest_hov { p.accent_text } else { p.text_secondary },
                            );
                            draw_icon_btn_bg(ctx, del_rc, del_hov, true, p);
                            draw_icon_close(
                                ctx,
                                &gpu.round_stroke,
                                del_rc.cx(),
                                del_rc.cy(),
                                3.6,
                                if del_hov {
                                    p.text_on_brand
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
                st.scroll_offset,
                content_h,
                0.85,
                p,
            );

            draw_pill_button(
                ctx,
                gpu,
                clear_rc,
                "清空历史",
                false,
                st.hovered_clear,
                st.items.is_empty(),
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
                cursor_resize = grip.contains(mx, my);

                let new_close = close_btn_rect(st.width_dip).contains(mx, my);
                let new_clear = clear_btn_rect(st.width_dip, st.height_dip).contains(mx, my);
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
            enum ClickAction {
                None,
                Close,
                DragWindow,
                StartResize,
                Restore(
                    Rc<JsonLinesStorage<RecycleBinItem>>,
                    Vec<RecycleBinItem>,
                    Rc<dyn Fn(RecycleBinItem)>,
                    RecycleBinItem,
                ),
                DeleteOne(Rc<JsonLinesStorage<RecycleBinItem>>, Vec<RecycleBinItem>),
                ConfirmClear,
            }
            let action = HIST_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return ClickAction::None;
                };
                let Some(st) = guard.as_mut() else {
                    return ClickAction::None;
                };
                let scale = st.dpi as f32 / 96.0;
                let mx = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;

                if close_btn_rect(st.width_dip).contains(mx, my) {
                    return ClickAction::Close;
                }
                let grip = RectF::new(st.width_dip - 14.0, st.height_dip - 14.0, 14.0, 14.0);
                if grip.contains(mx, my) {
                    st.resize.begin(st.width_dip, st.height_dip);
                    return ClickAction::StartResize;
                }
                if clear_btn_rect(st.width_dip, st.height_dip).contains(mx, my)
                    && !st.items.is_empty()
                {
                    return ClickAction::ConfirmClear;
                }
                let (hit_row, hit_btn) = hit_test_history_row(st, mx, my);
                if let Some(row) = hit_row
                    && row < st.items.len()
                {
                    match hit_btn {
                        Some(HistCardBtn::Restore) => {
                            let restored = st.items.remove(row);
                            clamp_scroll(st);
                            let (next_row, next_btn) = hit_test_history_row(st, mx, my);
                            st.hovered_row = next_row;
                            st.hovered_card_btn = next_btn;
                            return ClickAction::Restore(
                                Rc::clone(&st.storage),
                                st.items.clone(),
                                Rc::clone(&st.on_restore),
                                restored,
                            );
                        }
                        Some(HistCardBtn::Delete) => {
                            st.items.remove(row);
                            clamp_scroll(st);
                            let (next_row, next_btn) = hit_test_history_row(st, mx, my);
                            st.hovered_row = next_row;
                            st.hovered_card_btn = next_btn;
                            return ClickAction::DeleteOne(
                                Rc::clone(&st.storage),
                                st.items.clone(),
                            );
                        }
                        None => {}
                    }
                }
                if my <= TITLE_H {
                    return ClickAction::DragWindow;
                }
                ClickAction::None
            });

            match action {
                ClickAction::Close => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
                ClickAction::StartResize => set_window_capture(hwnd),
                ClickAction::DragWindow => begin_caption_drag_and_clamp(hwnd),
                ClickAction::Restore(storage, snap, cb, item) => {
                    let _ = storage.save(&snap);
                    cb(item);
                    render_history();
                }
                ClickAction::DeleteOne(storage, snap) => {
                    let _ = storage.save(&snap);
                    record_step("TodoHistory", "已单项彻底删除回收站记录");
                    render_history();
                }
                ClickAction::ConfirmClear => {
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
        WM_LBUTTONUP => {
            let was_resizing = HIST_STATE.with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .and_then(|mut g| g.as_mut().map(|st| st.resize.finish()))
                    .unwrap_or(false)
            });
            if was_resizing {
                release_window_capture();
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            HIST_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    st.resize.finish();
                }
            });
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
