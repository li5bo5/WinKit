use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::Instant;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetWindowRect, IDC_ARROW, IDC_SIZENWSE, KillTimer,
    LoadCursorW, MA_NOACTIVATE, PostMessageW, SC_MINIMIZE, SIZE_MINIMIZED, SW_HIDE, SW_RESTORE,
    SW_SHOW, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetCursor, SetTimer,
    SetWindowPos, ShowWindow, WINDOWPOS, WM_APP, WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SHOWWINDOW, WM_SIZE, WM_SYSCOMMAND,
    WM_TIMER, WM_WINDOWPOSCHANGING, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::domain::clipboard_policy::prune_expired_recycle_bin;
use crate::domain::model::{AppSettings, RecycleBinItem, TodoItem, new_uuid_v4};
use crate::domain::todo_policy::{
    partition_completed_to_bottom, reindex_orders, restore_todo_item, toggle_todo_completed,
    uncompleted_end_index,
};
use crate::domain::window_layout::{
    DEFAULT_TODO_H_DIP, DEFAULT_TODO_W_DIP, LayerState, MIN_TODO_H_DIP, MIN_TODO_W_DIP,
    compute_drag_scroll_step, compute_drag_target_index, default_todo_bounds_px,
    resolve_saved_todo_bounds_px,
};
use crate::platform::theme_sys::ThemePalette;
use crate::platform::win_layer::{
    ensure_window_above_desktop, ensure_window_above_desktop_if_covered, enum_monitor_metrics_px,
    force_set_foreground_window, is_cursor_in_header_band, is_window_uncovered, now_epoch_secs,
    now_iso8601_local, primary_dpi_scale, primary_monitor_metrics_px, record_step,
    sync_todo_layer_outside_borrow,
};
use crate::storage::jsonl::{DebouncedJsonLinesStorage, JsonLinesStorage};
use crate::ui::backdrop::apply_window_backdrop;
use crate::ui::gpu::SharedGpu;
use crate::ui::surface::WindowSurface;
use crate::ui::tokens::{
    EmptyGlyph, H_PAD, RADIUS_WINDOW, SpringTrack, draw_icon_close, draw_icon_passthrough,
    draw_icon_pin, draw_icon_plus,
};
use crate::ui::widgets::{
    RectF, draw_empty_state, draw_hairline_separator, draw_icon_btn_bg, draw_resize_grip,
    draw_row_highlight, draw_row_highlight_state, draw_text, draw_thin_scrollbar,
    draw_todo_check_circle, draw_window_shell,
};
use crate::ui::windows::todo_edit::{
    active_todo_edit_hwnd, commit_and_close_todo_edit_dialog, is_todo_edit_open,
    open_todo_edit_dialog, should_block_owner_input, update_todo_edit_theme,
};
use crate::ui::windows::todo_history::{
    refresh_todo_history_if_open, show_todo_history_window, update_todo_history_theme,
};
use crate::ui::windows::window_shell::{
    ResizeSession, apply_wm_dpichanged, beep_warning, begin_caption_drag_and_clamp_moved,
    cursor_client_dip, lparam_point_dip, notify_storage_fault, paint_window, register_window_class,
    release_window_capture, set_window_capture, sync_window_dpi_size, track_mouse_leave,
};

const TODO_CLASS: PCWSTR = w!("WinKit_TodoMainWindow_v3");
const MIN_W: f32 = MIN_TODO_W_DIP;
const MIN_H: f32 = MIN_TODO_H_DIP;
const BOTTOM_GRIP_H: f32 = 14.0;
const TODO_DEBOUNCE_MS: u64 = 300;
const DISPLAY_RECONCILE_DEBOUNCE_MS: u32 = 600;

const TIMER_ANIM: usize = 101;
const TIMER_PASSTHROUGH: usize = 102;
const TIMER_ZORDER_DELAY: usize = 103;
const TIMER_DRAG_SCROLL: usize = 104;
const TIMER_WIND_RECHECK: usize = 105;
const TIMER_DISPLAY_RECONCILE: usize = 106;

const WM_APP_ENSURE_ZORDER: u32 = WM_APP + 11;

// 供 WndProc 零 RefCell 借用拦截 Win+D 最小化/隐藏，并区分主动隐藏防复活
static IS_EXPLICITLY_HIDING: AtomicBool = AtomicBool::new(false);
static IS_PROGRAMMATIC_MOVING: AtomicBool = AtomicBool::new(false);
static IS_VISIBLE_ATOM: AtomicBool = AtomicBool::new(false);
static IS_PINNED_ATOM: AtomicBool = AtomicBool::new(false);
static PREFERENCES_OPEN_ATOM: AtomicBool = AtomicBool::new(false);
static TODO_HWND_RAW: AtomicIsize = AtomicIsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TodoTopBtn {
    Add,
    Pin,
    PassThrough,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TodoPressed {
    Top(TodoTopBtn),
    Bullet(usize),
    Delete(usize),
}

pub fn set_preferences_window_open(open: bool) {
    PREFERENCES_OPEN_ATOM.store(open, Ordering::Relaxed);
    if open {
        commit_and_close_todo_edit_dialog();
    }
}

pub fn todo_main_hwnd() -> HWND {
    HWND(TODO_HWND_RAW.load(Ordering::Relaxed) as *mut c_void)
}

pub struct TodoHostCallbacks {
    pub on_save_settings_silent: Rc<dyn Fn(AppSettings)>,
}

struct DragOrderState {
    from_idx: usize,
    target_idx: usize,
    start_mouse_y_dip: f32,
    grab_offset_in_row: f32,
    drag_active: bool,
    drag_offset_y: f32,
    item_h: f32,
    last_mouse_y_dip: f32,
}

struct TodoMainState {
    hwnd: HWND,
    dpi: u32,
    width_dip: f32,
    height_dip: f32,
    settings: AppSettings,
    palette: ThemePalette,
    layer: LayerState,
    header_lifted: bool,
    is_visible: bool,

    gpu: Rc<SharedGpu>,
    surface: Option<WindowSurface>,
    todo_store: Rc<DebouncedJsonLinesStorage<TodoItem>>,
    recycle_store: Rc<JsonLinesStorage<RecycleBinItem>>,
    callbacks: TodoHostCallbacks,

    items: Vec<TodoItem>,
    cached_row_heights: Vec<f32>,
    row_heights_dirty: bool,
    last_measured_width_dip: f32,
    scroll_offset: f32,
    hovered_titlebar: bool,
    hovered_row: Option<usize>,
    hovered_bullet_btn: bool,
    hovered_delete_btn: bool,
    hovered_top_btn: Option<TodoTopBtn>,
    pressed: Option<TodoPressed>,
    highlight_y: SpringTrack,
    highlight_h: SpringTrack,
    last_anim_tick: Instant,
    anim_running: bool,

    drag: Option<DragOrderState>,
    resize: ResizeSession,
}

static TODO_REG: Once = Once::new();

thread_local! {
    static TODO_STATE: RefCell<Option<TodoMainState>> = const { RefCell::new(None) };
}

pub fn init_todo_main_window(
    gpu: Rc<SharedGpu>,
    settings: AppSettings,
    palette: ThemePalette,
    todo_store: Rc<DebouncedJsonLinesStorage<TodoItem>>,
    recycle_store: Rc<JsonLinesStorage<RecycleBinItem>>,
    callbacks: TodoHostCallbacks,
) -> HWND {
    ensure_class_registered();

    let layer = LayerState::from_persisted(settings.todo_is_pinned, settings.todo_is_pass_through);
    IS_PINNED_ATOM.store(layer.is_pinned(), Ordering::Relaxed);

    let monitors = enum_monitor_metrics_px();
    let primary = primary_monitor_metrics_px();
    let p_scale = f64::from(primary.dpi.max(96)) / 96.0;
    let (init_rect, init_dpi, w_dip, h_dip) = match (
        settings.todo_window_left,
        settings.todo_window_top,
        settings.todo_window_width,
        settings.todo_window_height,
    ) {
        (Some(l), Some(t), Some(w), Some(h)) => {
            if let Some(resolved) = resolve_saved_todo_bounds_px(l, t, w, h, p_scale, &monitors) {
                resolved
            } else {
                let (rc, dpi) =
                    default_todo_bounds_px(primary, DEFAULT_TODO_W_DIP, DEFAULT_TODO_H_DIP);
                (rc, dpi, DEFAULT_TODO_W_DIP, DEFAULT_TODO_H_DIP)
            }
        }
        _ => {
            let (rc, dpi) = default_todo_bounds_px(primary, DEFAULT_TODO_W_DIP, DEFAULT_TODO_H_DIP);
            (rc, dpi, DEFAULT_TODO_W_DIP, DEFAULT_TODO_H_DIP)
        }
    };

    let hwnd = unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW,
            TODO_CLASS,
            w!("WinKit 待办"),
            WS_POPUP,
            init_rect.left,
            init_rect.top,
            init_rect.width(),
            init_rect.height(),
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("创建 TodoMainWindow 失败")
    };

    let actual_dpi = sync_window_dpi_size(hwnd, w_dip, h_dip, init_dpi);
    let scale = actual_dpi as f32 / 96.0;
    let phys_w = (w_dip * scale).round().max(1.0) as u32;
    let phys_h = (h_dip * scale).round().max(1.0) as u32;

    let mut items = todo_store.load().items;
    if todo_store.has_read_fault() {
        notify_storage_fault("todos.jsonl");
    }
    items.sort_by_key(|i| i.order);
    partition_completed_to_bottom(&mut items);

    let mut surface = WindowSurface::new(&gpu, hwnd).ok();
    if let Some(surf) = surface.as_mut() {
        let _ = surf.ensure_sized(&gpu, phys_w, phys_h, actual_dpi, RADIUS_WINDOW);
    }

    TODO_HWND_RAW.store(hwnd.0 as isize, Ordering::Relaxed);
    IS_VISIBLE_ATOM.store(true, Ordering::Release);
    let gpu_title_h = gpu.content_metrics().title_bar_h;
    TODO_STATE.with(|cell| {
        *cell.borrow_mut() = Some(TodoMainState {
            hwnd,
            dpi: actual_dpi,
            width_dip: w_dip,
            height_dip: h_dip,
            settings,
            palette,
            layer,
            header_lifted: false,
            is_visible: true,
            gpu,
            surface,
            todo_store,
            recycle_store,
            callbacks,
            items,
            cached_row_heights: Vec::new(),
            row_heights_dirty: true,
            last_measured_width_dip: w_dip,
            scroll_offset: 0.0,
            hovered_titlebar: false,
            hovered_row: None,
            hovered_bullet_btn: false,
            hovered_delete_btn: false,
            hovered_top_btn: None,
            pressed: None,
            highlight_y: SpringTrack::new(gpu_title_h, 24.0),
            highlight_h: SpringTrack::new(34.0, 24.0),
            last_anim_tick: Instant::now(),
            anim_running: false,
            drag: None,
            resize: ResizeSession::new(),
        });
    });

    apply_window_backdrop(hwnd, palette.is_dark);
    sync_todo_layer_outside_borrow(hwnd, layer, false, false, false);
    if layer.is_pass_through() {
        unsafe {
            let _ = SetTimer(Some(hwnd), TIMER_PASSTHROUGH, 40, None);
        }
    }
    render_todo();
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = force_set_foreground_window(hwnd);
    }
    hwnd
}

pub fn notify_desktop_foreground_or_win_d(from_win_d_key: bool) {
    if !IS_VISIBLE_ATOM.load(Ordering::Acquire)
        || IS_EXPLICITLY_HIDING.load(Ordering::Acquire)
        || IS_PINNED_ATOM.load(Ordering::Relaxed)
    {
        return;
    }
    let hwnd = todo_main_hwnd();
    if hwnd.0.is_null() {
        return;
    }
    let _ = ensure_window_above_desktop_if_covered(hwnd, false);
    unsafe {
        let _ = SetTimer(Some(hwnd), TIMER_ZORDER_DELAY, 35, None);
        if from_win_d_key {
            let _ = SetTimer(Some(hwnd), TIMER_WIND_RECHECK, 110, None);
        }
    }
}

pub fn notify_taskbar_recreated() {
    if !IS_VISIBLE_ATOM.load(Ordering::Acquire) || IS_EXPLICITLY_HIDING.load(Ordering::Acquire) {
        return;
    }
    let hwnd = todo_main_hwnd();
    if hwnd.0.is_null() {
        return;
    }
    let _ = ensure_window_above_desktop_if_covered(hwnd, IS_PINNED_ATOM.load(Ordering::Relaxed));
    unsafe {
        let _ = SetTimer(Some(hwnd), TIMER_ZORDER_DELAY, 35, None);
    }
}

pub fn toggle_todo_visibility() {
    let snapshot = TODO_STATE.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|st| (st.hwnd, st.is_visible, st.layer)))
    });
    let Some((hwnd, is_visible, layer)) = snapshot else {
        return;
    };

    let uncovered = is_window_uncovered(
        hwnd,
        is_visible,
        layer.is_pass_through(),
        active_todo_edit_hwnd(),
    );
    if uncovered {
        hide_todo_main_outside_borrow();
    } else {
        show_todo_main_outside_borrow(true);
    }
}

pub fn hide_todo_main_outside_borrow() {
    commit_and_close_todo_edit_dialog();
    let info = TODO_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            st.is_visible = false;
            st.drag = None;
            st.resize.finish();
            st.hovered_titlebar = false;
            st.hovered_row = None;
            st.hovered_bullet_btn = false;
            st.hovered_delete_btn = false;
            st.hovered_top_btn = None;
            st.pressed = None;
            return Some(st.hwnd);
        }
        None
    });
    let Some(hwnd) = info else { return };

    IS_VISIBLE_ATOM.store(false, Ordering::Release);
    IS_EXPLICITLY_HIDING.store(true, Ordering::Release);
    release_window_capture();
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_PASSTHROUGH);
        let _ = KillTimer(Some(hwnd), TIMER_ANIM);
        let _ = KillTimer(Some(hwnd), TIMER_ZORDER_DELAY);
        let _ = KillTimer(Some(hwnd), TIMER_WIND_RECHECK);
        let _ = KillTimer(Some(hwnd), TIMER_DRAG_SCROLL);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    IS_EXPLICITLY_HIDING.store(false, Ordering::Release);

    TODO_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            st.anim_running = false;
            if let Some(surf) = st.surface.as_mut() {
                surf.release_buffers(&st.gpu);
            }
        }
    });
}

pub fn show_todo_main_outside_borrow(activate: bool) {
    let info = TODO_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        st.is_visible = true;
        let scale = st.dpi as f32 / 96.0;
        let pw = (st.width_dip * scale).round().max(1.0) as u32;
        let ph = (st.height_dip * scale).round().max(1.0) as u32;
        if let Some(surf) = st.surface.as_mut() {
            let _ = surf.ensure_sized(&st.gpu, pw, ph, st.dpi, RADIUS_WINDOW);
        }
        Some((st.hwnd, st.layer, st.header_lifted, st.palette.is_dark))
    });
    let Some((hwnd, layer, header_lifted, is_dark)) = info else {
        return;
    };

    IS_VISIBLE_ATOM.store(true, Ordering::Release);
    apply_window_backdrop(hwnd, is_dark);
    render_todo();
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
    }
    sync_todo_layer_outside_borrow(hwnd, layer, header_lifted, true, activate);
    if layer.is_pass_through() {
        unsafe {
            let _ = SetTimer(Some(hwnd), TIMER_PASSTHROUGH, 40, None);
        }
    }
    if activate {
        let _ = force_set_foreground_window(hwnd);
    }
}

pub fn update_todo_theme(palette: ThemePalette) {
    let info = TODO_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            st.palette = palette;
            st.row_heights_dirty = true;
            clamp_scroll(st);
            return Some((st.hwnd, st.is_visible));
        }
        None
    });
    if let Some((hwnd, is_visible)) = info {
        apply_window_backdrop(hwnd, palette.is_dark);
        if is_visible {
            render_todo();
        }
    }
    update_todo_edit_theme(palette);
    update_todo_history_theme(palette);
}

pub fn apply_todo_settings(settings: AppSettings, palette: ThemePalette) {
    let retention_days = settings.recycle_bin_retention_days;
    let mut retention_changed = false;
    let info = TODO_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            retention_changed =
                settings.recycle_bin_retention_days != st.settings.recycle_bin_retention_days;
            let new_layer =
                LayerState::from_persisted(settings.todo_is_pinned, settings.todo_is_pass_through);
            let layer_changed = new_layer != st.layer;
            let layout_changed = settings.todo_expanded_display != st.settings.todo_expanded_display
                || settings.content_font_size != st.settings.content_font_size;
            st.layer = new_layer;
            if !new_layer.is_pass_through() {
                st.header_lifted = false;
            }
            IS_PINNED_ATOM.store(new_layer.is_pinned(), Ordering::Relaxed);
            st.settings = settings;
            st.settings.todo_is_pinned = new_layer.is_pinned();
            st.settings.todo_is_pass_through = new_layer.is_pass_through();
            st.palette = palette;
            if layout_changed {
                st.row_heights_dirty = true;
            }
            st.pressed = None;
            clamp_scroll(st);
            return Some((st.hwnd, st.is_visible, new_layer, st.header_lifted, layer_changed));
        }
        None
    });
    if let Some((hwnd, is_visible, layer, lifted, layer_changed)) = info {
        apply_window_backdrop(hwnd, palette.is_dark);
        if layer_changed {
            sync_todo_layer_outside_borrow(hwnd, layer, lifted, false, false);
            unsafe {
                if layer.is_pass_through() && is_visible {
                    let _ = SetTimer(Some(hwnd), TIMER_PASSTHROUGH, 40, None);
                } else {
                    let _ = KillTimer(Some(hwnd), TIMER_PASSTHROUGH);
                }
            }
        }
        if is_visible {
            render_todo();
        }
    }
    update_todo_edit_theme(palette);
    if retention_changed {
        refresh_todo_history_if_open(Some(palette), Some(retention_days));
    } else {
        update_todo_history_theme(palette);
    }
}

// 必须在释放 TODO_STATE 借用后调用；期间屏蔽内核同步重入的 WM_DPICHANGED，避免 suggested 矩形顶偏目标坐标
fn move_todo_window_programmatic(
    hwnd: HWND,
    target_x: i32,
    target_y: i32,
    w_dip: f32,
    h_dip: f32,
    est_dpi: u32,
) {
    if hwnd.0.is_null() {
        return;
    }
    let est_scale = est_dpi.max(96) as f32 / 96.0;
    let init_w = (w_dip * est_scale).round().max(1.0) as i32;
    let init_h = (h_dip * est_scale).round().max(1.0) as i32;

    IS_PROGRAMMATIC_MOVING.store(true, Ordering::Release);
    let (actual_dpi, final_w, final_h) = unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            target_x,
            target_y,
            init_w,
            init_h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let actual = GetDpiForWindow(hwnd).max(96);
        let actual_scale = actual as f32 / 96.0;
        let fw = (w_dip * actual_scale).round().max(1.0) as i32;
        let fh = (h_dip * actual_scale).round().max(1.0) as i32;
        if fw != init_w || fh != init_h {
            let _ = SetWindowPos(
                hwnd,
                None,
                target_x,
                target_y,
                fw,
                fh,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        (actual, fw as u32, fh as u32)
    };
    IS_PROGRAMMATIC_MOVING.store(false, Ordering::Release);

    let need_draw = TODO_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            st.dpi = actual_dpi;
            st.width_dip = w_dip;
            st.height_dip = h_dip;
            st.row_heights_dirty = true;
            clamp_scroll(st);
            if st.is_visible
                && let Some(surf) = st.surface.as_mut()
            {
                let _ = surf.ensure_sized(&st.gpu, final_w, final_h, actual_dpi, RADIUS_WINDOW);
            }
            return st.is_visible;
        }
        false
    });
    if need_draw {
        render_todo();
    }
}

pub fn reset_todo_to_default_bounds() {
    let primary = primary_monitor_metrics_px();
    let p_scale = f64::from(primary.dpi.max(96)) / 96.0;
    let (def_rc, def_dpi) =
        default_todo_bounds_px(primary, DEFAULT_TODO_W_DIP, DEFAULT_TODO_H_DIP);

    let info = TODO_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        st.settings.todo_window_left = Some(f64::from(def_rc.left) / p_scale);
        st.settings.todo_window_top = Some(f64::from(def_rc.top) / p_scale);
        st.settings.todo_window_width = Some(f64::from(DEFAULT_TODO_W_DIP));
        st.settings.todo_window_height = Some(f64::from(DEFAULT_TODO_H_DIP));
        Some((
            st.hwnd,
            Rc::clone(&st.callbacks.on_save_settings_silent),
            st.settings.clone(),
        ))
    });

    if let Some((hwnd, save_cb, settings_snap)) = info {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_DISPLAY_RECONCILE);
        }
        save_cb(settings_snap);
        move_todo_window_programmatic(
            hwnd,
            def_rc.left,
            def_rc.top,
            DEFAULT_TODO_W_DIP,
            DEFAULT_TODO_H_DIP,
            def_dpi,
        );
        show_todo_main_outside_borrow(true);
    }
}

fn reconcile_todo_bounds_for_current_displays(hwnd: HWND) {
    let monitors = enum_monitor_metrics_px();
    if monitors.is_empty() {
        return;
    }
    let snap = TODO_STATE.with(|cell| {
        let Ok(guard) = cell.try_borrow() else {
            return None;
        };
        let st = guard.as_ref()?;
        if st.resize.is_active() {
            return None;
        }
        Some((
            st.settings.todo_window_left,
            st.settings.todo_window_top,
            st.settings.todo_window_width,
            st.settings.todo_window_height,
            st.width_dip,
            st.height_dip,
            st.dpi,
        ))
    });
    let Some((saved_l, saved_t, saved_w, saved_h, cur_w_dip, cur_h_dip, cur_dpi)) = snap else {
        return;
    };

    let primary = primary_monitor_metrics_px();
    let p_scale = f64::from(primary.dpi.max(96)) / 96.0;
    let (target_rc, target_dpi, target_w_dip, target_h_dip) =
        match (saved_l, saved_t, saved_w, saved_h) {
            (Some(l), Some(t), Some(w), Some(h)) => {
                if let Some(resolved) =
                    resolve_saved_todo_bounds_px(l, t, w, h, p_scale, &monitors)
                {
                    resolved
                } else {
                    let (rc, dpi) = default_todo_bounds_px(primary, cur_w_dip, cur_h_dip);
                    (rc, dpi, cur_w_dip, cur_h_dip)
                }
            }
            _ => {
                let (rc, dpi) = default_todo_bounds_px(primary, cur_w_dip, cur_h_dip);
                (rc, dpi, cur_w_dip, cur_h_dip)
            }
        };

    let mut cur_rc = RECT::default();
    let need_move = if unsafe { GetWindowRect(hwnd, &mut cur_rc).is_ok() } {
        cur_rc.left != target_rc.left
            || cur_rc.top != target_rc.top
            || (cur_rc.right - cur_rc.left) != target_rc.width()
            || (cur_rc.bottom - cur_rc.top) != target_rc.height()
            || cur_dpi != target_dpi
    } else {
        true
    };
    if !need_move {
        return;
    }

    move_todo_window_programmatic(
        hwnd,
        target_rc.left,
        target_rc.top,
        target_w_dip,
        target_h_dip,
        target_dpi,
    );
    record_step("Todo", "显示器拓扑变化后已按权威坐标校准待办窗口位置与缩放");
}

pub fn open_todo_history() {
    let init_data = TODO_STATE.with(|cell| {
        cell.try_borrow().ok().and_then(|g| {
            g.as_ref().map(|st| {
                (
                    Rc::clone(&st.gpu),
                    st.palette,
                    Rc::clone(&st.recycle_store),
                    st.settings.recycle_bin_retention_days,
                )
            })
        })
    });
    let Some((gpu, palette, recycle_store, retention_days)) = init_data else {
        return;
    };

    let on_restore: Rc<dyn Fn(RecycleBinItem) -> bool> = Rc::new(|rec| {
        restore_item_from_recycle_bin(rec)
    });
    show_todo_history_window(gpu, palette, recycle_store, retention_days, on_restore);
}

fn restore_item_from_recycle_bin(rec: RecycleBinItem) -> bool {
    enum Prep {
        Fault,
        AlreadyPresent,
        Inserted(Rc<DebouncedJsonLinesStorage<TodoItem>>, Vec<TodoItem>, bool),
        Unavailable,
    }
    let rec_id = rec.id.clone();
    let prep = TODO_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return Prep::Unavailable;
        };
        let Some(st) = guard.as_mut() else {
            return Prep::Unavailable;
        };
        if st.todo_store.has_read_fault() {
            return Prep::Fault;
        }
        if st.items.iter().any(|x| x.id == rec.id) {
            return Prep::AlreadyPresent;
        }
        let todo = TodoItem {
            id: rec.id,
            title: rec.title,
            created_at: rec.created_at,
            order: 0,
            is_completed: false,
        };
        let Some(insert_idx) = restore_todo_item(&mut st.items, todo) else {
            return Prep::AlreadyPresent;
        };
        st.pressed = None;
        st.row_heights_dirty = true;
        ensure_row_heights(st);
        let vp = list_viewport(st);
        let bottom_of_inserted: f32 = st.cached_row_heights.iter().take(insert_idx + 1).sum();
        if bottom_of_inserted > st.scroll_offset + vp.h {
            st.scroll_offset = (bottom_of_inserted - vp.h).max(0.0);
        }
        clamp_scroll(st);
        Prep::Inserted(Rc::clone(&st.todo_store), st.items.clone(), st.is_visible)
    });
    match prep {
        Prep::Fault => {
            notify_storage_fault("todos.jsonl");
            false
        }
        Prep::AlreadyPresent => true,
        Prep::Unavailable => false,
        Prep::Inserted(store, items_snap, should_render) => {
            if store.save_sync(&items_snap).is_err() {
                TODO_STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                    {
                        st.items.retain(|it| it.id != rec_id);
                        reindex_orders(&mut st.items);
                        st.row_heights_dirty = true;
                        clamp_scroll(st);
                    }
                });
                return false;
            }
            record_step("Todo", "已从回收站还原待办至未完成区末尾");
            if should_render {
                render_todo();
            }
            true
        }
    }
}

pub fn flush_todo_storage() {
    TODO_STATE.with(|cell| {
        if let Ok(guard) = cell.try_borrow()
            && let Some(st) = guard.as_ref()
        {
            let _ = st.todo_store.flush();
        }
    });
}

fn todo_bullet_btn_rect(ry: f32, rh: f32) -> RectF {
    let cx = H_PAD + 5.0;
    let cy = ry + rh * 0.5;
    RectF::new((cx - 11.0).max(2.0), cy - 11.0, 22.0, 22.0)
}

fn persist_bounds_and_layer_silent() {
    let snapshot = TODO_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(st.hwnd, &mut rc).is_ok() } {
            let p_scale = primary_dpi_scale();
            st.settings.todo_window_left = Some(f64::from(rc.left) / p_scale);
            st.settings.todo_window_top = Some(f64::from(rc.top) / p_scale);
            st.settings.todo_window_width = Some(f64::from(st.width_dip));
            st.settings.todo_window_height = Some(f64::from(st.height_dip));
        }
        st.settings.todo_is_pinned = st.layer.is_pinned();
        st.settings.todo_is_pass_through = st.layer.is_pass_through();
        Some((Rc::clone(&st.callbacks.on_save_settings_silent), st.settings.clone()))
    });
    if let Some((cb, settings)) = snapshot {
        cb(settings);
    }
}

fn persist_layer_only_silent() {
    let snapshot = TODO_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        st.settings.todo_is_pinned = st.layer.is_pinned();
        st.settings.todo_is_pass_through = st.layer.is_pass_through();
        Some((Rc::clone(&st.callbacks.on_save_settings_silent), st.settings.clone()))
    });
    if let Some((cb, settings)) = snapshot {
        cb(settings);
    }
}

fn list_viewport(st: &TodoMainState) -> RectF {
    let title_h = st.gpu.content_metrics().title_bar_h;
    RectF::new(
        0.0,
        title_h,
        st.width_dip,
        (st.height_dip - title_h - BOTTOM_GRIP_H).max(30.0),
    )
}

fn top_button_rects(w_dip: f32, title_h: f32) -> [RectF; 4] {
    let btn_sz = 26.0;
    let gap = 2.0;
    let y = ((title_h - btn_sz) * 0.5).round();
    let right_end = w_dip - H_PAD + 4.0;
    [
        RectF::new(right_end - btn_sz * 4.0 - gap * 3.0, y, btn_sz, btn_sz),
        RectF::new(right_end - btn_sz * 3.0 - gap * 2.0, y, btn_sz, btn_sz),
        RectF::new(right_end - btn_sz * 2.0 - gap, y, btn_sz, btn_sz),
        RectF::new(right_end - btn_sz, y, btn_sz, btn_sz),
    ]
}

fn ensure_row_heights(st: &mut TodoMainState) {
    if !st.row_heights_dirty && st.cached_row_heights.len() == st.items.len() {
        return;
    }
    let m = st.gpu.content_metrics();
    let text_w = (st.width_dip - H_PAD * 2.0 - m.todo_text_offset_x).max(40.0);
    let lh = m.todo_line_h;
    let fmt = st.gpu.fmt_todo_wrap();
    let max_h = if st.settings.todo_expanded_display {
        (15.0 * lh).max(480.0)
    } else {
        3.0 * lh
    };
    st.cached_row_heights.clear();
    st.cached_row_heights.reserve(st.items.len());
    for it in &st.items {
        let th = st
            .gpu
            .measure_text_height(&it.title, &fmt, text_w, max_h)
            .clamp(lh, max_h);
        st.cached_row_heights.push((th + m.todo_row_pad_y).ceil());
    }
    st.last_measured_width_dip = st.width_dip;
    st.row_heights_dirty = false;
}

fn hit_test_todo_row(st: &mut TodoMainState, mx: f32, my: f32) -> (Option<usize>, bool, bool) {
    let vp = list_viewport(st);
    if !vp.contains(mx, my) {
        return (None, false, false);
    }
    ensure_row_heights(st);
    let mut y = vp.y - st.scroll_offset;
    for (i, &rh) in st.cached_row_heights.iter().enumerate() {
        if my >= y && my < y + rh {
            let bullet_rc = todo_bullet_btn_rect(y, rh);
            let del_rc = RectF::new(st.width_dip - H_PAD - 22.0, y + (rh - 22.0) * 0.5, 22.0, 22.0);
            return (Some(i), bullet_rc.contains(mx, my), del_rc.contains(mx, my));
        }
        y += rh;
    }
    (None, false, false)
}

fn max_scroll_offset(st: &mut TodoMainState) -> f32 {
    let vp = list_viewport(st);
    ensure_row_heights(st);
    let total: f32 = st.cached_row_heights.iter().sum();
    (total - vp.h).max(0.0)
}

fn clamp_scroll(st: &mut TodoMainState) {
    let max_s = max_scroll_offset(st);
    st.scroll_offset = st.scroll_offset.clamp(0.0, max_s);
}

fn snap_row_highlight(st: &mut TodoMainState, row_idx: usize) {
    ensure_row_heights(st);
    if let Some(&rh) = st.cached_row_heights.get(row_idx) {
        let vp = list_viewport(st);
        let y =
            vp.y - st.scroll_offset + st.cached_row_heights.iter().take(row_idx).sum::<f32>();
        st.highlight_y.snap(y);
        st.highlight_h.snap(rh);
    }
}

fn sync_hover_from_cursor(st: &mut TodoMainState) {
    if let Some((mx, my)) = cursor_client_dip(st.hwnd, st.dpi) {
        let (row, bullet, del) = hit_test_todo_row(st, mx, my);
        st.hovered_row = row;
        st.hovered_bullet_btn = bullet;
        st.hovered_delete_btn = del;
        if let Some(r) = row {
            snap_row_highlight(st, r);
        }
    }
}

enum DiscretePressHit {
    Captured,
    Blocked,
    Miss,
}

fn try_capture_discrete_press(
    st: &mut TodoMainState,
    mx: f32,
    my: f32,
    prefs_open: bool,
) -> DiscretePressHit {
    let title_h = st.gpu.content_metrics().title_bar_h;
    let top_btns = top_button_rects(st.width_dip, title_h);
    let top_kinds = [
        TodoTopBtn::Add,
        TodoTopBtn::Pin,
        TodoTopBtn::PassThrough,
        TodoTopBtn::Close,
    ];
    for (&kind, rc) in top_kinds.iter().zip(top_btns.iter()) {
        if rc.contains(mx, my) {
            if kind == TodoTopBtn::Add && prefs_open {
                return DiscretePressHit::Blocked;
            }
            st.hovered_titlebar = true;
            st.hovered_top_btn = Some(kind);
            st.pressed = Some(TodoPressed::Top(kind));
            return DiscretePressHit::Captured;
        }
    }

    let (hit_row, hit_bullet, hit_del) = hit_test_todo_row(st, mx, my);
    if let Some(row) = hit_row {
        if hit_bullet {
            st.hovered_row = Some(row);
            st.hovered_bullet_btn = true;
            st.hovered_delete_btn = false;
            snap_row_highlight(st, row);
            st.pressed = Some(TodoPressed::Bullet(row));
            return DiscretePressHit::Captured;
        }
        if hit_del {
            st.hovered_row = Some(row);
            st.hovered_bullet_btn = false;
            st.hovered_delete_btn = true;
            snap_row_highlight(st, row);
            st.pressed = Some(TodoPressed::Delete(row));
            return DiscretePressHit::Captured;
        }
    }
    DiscretePressHit::Miss
}

fn mark_anim_timer_needed(st: &mut TodoMainState) -> bool {
    if !st.anim_running && (st.highlight_y.is_moving() || st.highlight_h.is_moving()) {
        st.anim_running = true;
        st.last_anim_tick = Instant::now();
        true
    } else {
        false
    }
}

fn recompute_drag_target(st: &mut TodoMainState) {
    let vp = list_viewport(st);
    let max_s = max_scroll_offset(st);
    let uncompleted_end = uncompleted_end_index(&st.items);
    let total_len = st.items.len();
    let mut centers = Vec::with_capacity(st.cached_row_heights.len());
    let mut acc = -st.scroll_offset;
    for &rh in &st.cached_row_heights {
        centers.push(acc + rh * 0.5);
        acc += rh;
    }
    let at_top = st.scroll_offset <= 0.5;
    let at_bottom = st.scroll_offset >= max_s - 0.5;
    if let Some(d) = st.drag.as_mut()
        && d.drag_active
    {
        d.drag_offset_y =
            (d.last_mouse_y_dip - vp.y - d.grab_offset_in_row).clamp(0.0, (vp.h - d.item_h).max(0.0));
        let raw_target = compute_drag_target_index(
            d.drag_offset_y,
            d.item_h,
            vp.h,
            &centers,
            d.from_idx,
            at_top,
            at_bottom,
        );
        let is_done = st
            .items
            .get(d.from_idx)
            .map(|it| it.is_completed)
            .unwrap_or(false);
        d.target_idx = if is_done {
            let lo = uncompleted_end.min(total_len.saturating_sub(1));
            raw_target.clamp(lo, total_len.saturating_sub(1))
        } else {
            let hi = uncompleted_end.saturating_sub(1);
            raw_target.clamp(0, hi)
        };
    }
}

fn render_todo() {
    TODO_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return;
        };
        let Some(st) = guard.as_mut() else {
            return;
        };
        if !st.is_visible {
            return;
        }
        ensure_row_heights(st);
        let title_h = st.gpu.content_metrics().title_bar_h;
        let content_h: f32 = st.cached_row_heights.iter().sum();
        let vp = list_viewport(st);
        let top_btns = top_button_rects(st.width_dip, title_h);

        let Some(surf) = st.surface.as_mut() else {
            return;
        };
        let gpu = &st.gpu;
        let p = &st.palette;
        let w = st.width_dip;
        let h = st.height_dip;
        let heights = &st.cached_row_heights;
        let show_top_btns = matches!(st.pressed, Some(TodoPressed::Top(_)))
            || if st.layer.is_pass_through() {
                st.header_lifted
            } else {
                st.hovered_titlebar
            };

        let _ = surf.render(gpu, |ctx| {
            draw_window_shell(ctx, w, h, p, st.layer.is_pinned());

            let fmt_title = gpu.fmt_title();
            draw_text(
                ctx,
                "待办清单",
                &fmt_title,
                RectF::new(H_PAD, 0.0, (w - H_PAD * 2.0 - 108.0).max(60.0), title_h),
                p.text_primary,
            );

            if show_top_btns {
                let kinds = [
                    TodoTopBtn::Add,
                    TodoTopBtn::Pin,
                    TodoTopBtn::PassThrough,
                    TodoTopBtn::Close,
                ];
                for (&kind, &rc) in kinds.iter().zip(top_btns.iter()) {
                    let hov = st.hovered_top_btn == Some(kind);
                    let prs = st.pressed == Some(TodoPressed::Top(kind)) && hov;
                    let is_close = kind == TodoTopBtn::Close;
                    let cy = rc.cy() + if prs { 0.5 } else { 0.0 };
                    draw_icon_btn_bg(ctx, rc, hov, prs, is_close, p);
                    let icon_col = if is_close && hov {
                        p.text_on_danger
                    } else if (kind == TodoTopBtn::Pin && st.layer.is_pinned())
                        || (kind == TodoTopBtn::PassThrough && st.layer.is_pass_through())
                    {
                        p.accent_text
                    } else if hov {
                        p.text_primary
                    } else {
                        p.text_secondary
                    };
                    match kind {
                        TodoTopBtn::Add => {
                            draw_icon_plus(ctx, &gpu.round_stroke, rc.cx(), cy, icon_col)
                        }
                        TodoTopBtn::Pin => draw_icon_pin(
                            ctx,
                            &gpu.round_stroke,
                            rc.cx(),
                            cy,
                            st.layer.is_pinned(),
                            icon_col,
                        ),
                        TodoTopBtn::PassThrough => draw_icon_passthrough(
                            ctx,
                            &gpu.round_stroke,
                            rc.cx(),
                            cy,
                            st.layer.is_pass_through(),
                            icon_col,
                        ),
                        TodoTopBtn::Close => {
                            draw_icon_close(ctx, &gpu.round_stroke, rc.cx(), cy, 4.2, icon_col)
                        }
                    }
                }
            }

            unsafe {
                ctx.PushAxisAlignedClip(&vp.to_d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }

            if st.items.is_empty() {
                draw_empty_state(
                    ctx,
                    gpu,
                    vp,
                    EmptyGlyph::Todo,
                    "暂无待办",
                    Some("双击空白处或点右上角 ＋ 新建"),
                    p,
                );
            } else {
                if st.hovered_row.is_some() && st.drag.as_ref().is_none_or(|d| !d.drag_active) {
                    let hl_rc = RectF::new(
                        H_PAD - 6.0,
                        st.highlight_y.current,
                        (w - (H_PAD - 6.0) * 2.0).max(20.0),
                        st.highlight_h.current,
                    );
                    draw_row_highlight(ctx, hl_rc, false, p);
                }

                let active_drag = st.drag.as_ref().filter(|d| d.drag_active);
                let mut y = vp.y - st.scroll_offset;

                for (i, item) in st.items.iter().enumerate() {
                    let rh = heights[i];
                    if let Some(d) = active_drag
                        && d.from_idx == i
                    {
                        y += rh;
                        continue;
                    }
                    let shift_y = if let Some(d) = active_drag {
                        if d.from_idx < d.target_idx && i > d.from_idx && i <= d.target_idx {
                            -d.item_h
                        } else if d.from_idx > d.target_idx && i >= d.target_idx && i < d.from_idx {
                            d.item_h
                        } else {
                            0.0
                        }
                    } else {
                        0.0
                    };
                    let ry = y + shift_y;
                    if ry + rh >= vp.y && ry <= vp.bottom() {
                        let row_hov = st.hovered_row == Some(i) && active_drag.is_none();
                        let b_prs = st.pressed == Some(TodoPressed::Bullet(i))
                            && row_hov
                            && st.hovered_bullet_btn;
                        let d_prs = st.pressed == Some(TodoPressed::Delete(i))
                            && row_hov
                            && st.hovered_delete_btn;
                        draw_todo_row(
                            ctx,
                            gpu,
                            p,
                            w,
                            ry,
                            rh,
                            &item.title,
                            item.is_completed,
                            row_hov || st.pressed == Some(TodoPressed::Delete(i)),
                            row_hov && st.hovered_bullet_btn,
                            b_prs,
                            row_hov && st.hovered_delete_btn,
                            d_prs,
                            1.0,
                        );
                        if i + 1 < st.items.len() {
                            draw_hairline_separator(ctx, ry + rh - 0.5, w, p);
                        }
                    }
                    y += rh;
                }

                if let Some(d) = active_drag
                    && let Some(item) = st.items.get(d.from_idx)
                {
                    let ry = (vp.y + d.drag_offset_y).clamp(vp.y, (vp.bottom() - d.item_h).max(vp.y));
                    let hl_rc = RectF::new(H_PAD - 6.0, ry, (w - (H_PAD - 6.0) * 2.0).max(20.0), d.item_h);
                    draw_row_highlight_state(ctx, hl_rc, true, false, true, p);
                    draw_todo_row(
                        ctx,
                        gpu,
                        p,
                        w,
                        ry,
                        d.item_h,
                        &item.title,
                        item.is_completed,
                        false,
                        false,
                        false,
                        false,
                        false,
                        0.90,
                    );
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
                0.75,
                p,
            );

            if !st.layer.is_pinned() {
                draw_resize_grip(ctx, gpu, w, h, p);
            }
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_todo_row(
    ctx: &windows::Win32::Graphics::Direct2D::ID2D1DeviceContext,
    gpu: &SharedGpu,
    p: &ThemePalette,
    w: f32,
    ry: f32,
    rh: f32,
    title: &str,
    is_completed: bool,
    is_hovered: bool,
    bullet_hovered: bool,
    bullet_pressed: bool,
    del_hovered: bool,
    del_pressed: bool,
    alpha_scale: f32,
) {
    let bullet_cx = H_PAD + 5.0;
    let bullet_cy = ry + rh * 0.5;
    if bullet_hovered {
        let bullet_rc = todo_bullet_btn_rect(ry, rh);
        draw_icon_btn_bg(ctx, bullet_rc, bullet_hovered, bullet_pressed, false, p);
    }

    let m = gpu.content_metrics();
    draw_todo_check_circle(
        ctx,
        gpu,
        bullet_cx,
        bullet_cy + if bullet_pressed { 0.5 } else { 0.0 },
        m.bullet_radius,
        is_completed,
        bullet_hovered,
        bullet_pressed,
        alpha_scale,
        p,
    );

    let text_x = H_PAD + m.todo_text_offset_x;
    let text_w = (w - H_PAD - text_x).max(20.0);
    let mut fg = if is_completed {
        p.text_tertiary
    } else {
        p.text_primary
    };
    fg.a *= alpha_scale;
    let fmt_todo = gpu.fmt_todo_wrap();
    let pad_top = m.todo_row_pad_y * 0.5;
    draw_text(
        ctx,
        title,
        &fmt_todo,
        RectF::new(text_x, ry + pad_top, text_w, (rh - m.todo_row_pad_y).max(m.todo_line_h)),
        fg,
    );

    if is_hovered {
        let del_rc = RectF::new(w - H_PAD - 22.0, ry + (rh - 22.0) * 0.5, 22.0, 22.0);
        draw_icon_btn_bg(ctx, del_rc, del_hovered, del_pressed, true, p);
        draw_icon_close(
            ctx,
            &gpu.round_stroke,
            del_rc.cx(),
            del_rc.cy() + if del_pressed { 0.5 } else { 0.0 },
            3.6,
            if del_hovered {
                p.text_on_danger
            } else {
                p.text_secondary
            },
        );
    }
}

fn toggle_todo_completed_at(index: usize) {
    let blocked_by_fault = TODO_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            if st.todo_store.has_read_fault() {
                return true;
            }
            if toggle_todo_completed(&mut st.items, index).is_some() {
                st.row_heights_dirty = true;
                st.todo_store.queue_save(st.items.clone(), TODO_DEBOUNCE_MS);
                st.hovered_row = None;
                st.hovered_bullet_btn = false;
                st.hovered_delete_btn = false;
                clamp_scroll(st);
            }
        }
        false
    });
    if blocked_by_fault {
        beep_warning();
        record_step("Todo", "只读保护态拦截待办完成状态切换");
        notify_storage_fault("todos.jsonl");
    }
    render_todo();
}

fn delete_todo_at(index: usize) {
    let peek = TODO_STATE.with(|cell| {
        let Ok(guard) = cell.try_borrow() else {
            return None;
        };
        let st = guard.as_ref()?;
        let target = st.items.get(index)?.clone();
        Some((
            target,
            st.todo_store.has_read_fault(),
            Rc::clone(&st.recycle_store),
            st.settings.recycle_bin_retention_days,
        ))
    });
    let Some((target, todo_fault, recycle_store, retention_days)) = peek else {
        render_todo();
        return;
    };
    if todo_fault {
        beep_warning();
        record_step("Todo", "只读保护态拦截待办删除");
        render_todo();
        notify_storage_fault("todos.jsonl");
        return;
    }

    let mut rec_items = recycle_store.load().items;
    if recycle_store.has_read_fault() {
        beep_warning();
        record_step("Todo", "回收站只读保护态拦截待办删除");
        render_todo();
        notify_storage_fault("recycle_bin.jsonl");
        return;
    }
    prune_expired_recycle_bin(&mut rec_items, now_epoch_secs(), retention_days);
    if !rec_items.iter().any(|it| it.id == target.id) {
        rec_items.insert(
            0,
            RecycleBinItem {
                id: target.id.clone(),
                title: target.title,
                created_at: target.created_at,
                deleted_at: now_iso8601_local(),
            },
        );
    }
    if recycle_store.save(&rec_items).is_err() {
        render_todo();
        return;
    }

    let post = TODO_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        let pos = st.items.iter().position(|it| it.id == target.id)?;
        st.items.remove(pos);
        reindex_orders(&mut st.items);
        st.row_heights_dirty = true;
        st.hovered_row = None;
        st.hovered_bullet_btn = false;
        st.hovered_delete_btn = false;
        clamp_scroll(st);
        Some((Rc::clone(&st.todo_store), st.items.clone()))
    });
    if let Some((todo_store, items_snap)) = post {
        let _ = todo_store.save_sync(&items_snap);
        record_step("Todo", "已删除待办并移入回收站");
        render_todo();
        refresh_todo_history_if_open(None, None);
    } else {
        render_todo();
    }
}

fn delete_todo_by_id(todo_id: &str) {
    let idx = TODO_STATE.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|g| g.as_ref().and_then(|st| st.items.iter().position(|it| it.id == todo_id)))
    });
    if let Some(i) = idx {
        delete_todo_at(i);
    }
}

fn open_editor_for(todo_id: Option<String>) {
    let init = TODO_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        let existing = todo_id
            .as_deref()
            .and_then(|id| st.items.iter().find(|it| it.id == id).map(|it| it.title.clone()));
        if todo_id.is_some() && existing.is_none() {
            return None;
        }
        st.hovered_titlebar = false;
        st.hovered_row = None;
        st.hovered_bullet_btn = false;
        st.hovered_delete_btn = false;
        st.hovered_top_btn = None;
        st.pressed = None;
        st.drag = None;
        Some((st.hwnd, st.layer.is_pinned(), Rc::clone(&st.gpu), st.palette, existing))
    });
    let Some((hwnd, pinned, gpu, palette, existing)) = init else {
        return;
    };
    render_todo();

    open_todo_edit_dialog(
        hwnd,
        pinned,
        existing.as_deref(),
        gpu,
        palette,
        move |res| {
            let Some(text) = res else {
                return;
            };
            match todo_id {
                None => {
                    if text.is_empty() {
                        return;
                    }
                    let blocked = TODO_STATE.with(|cell| {
                        if let Ok(mut guard) = cell.try_borrow_mut()
                            && let Some(st) = guard.as_mut()
                        {
                            if st.todo_store.has_read_fault() {
                                return true;
                            }
                            let insert_idx = uncompleted_end_index(&st.items);
                            st.items.insert(
                                insert_idx,
                                TodoItem {
                                    id: new_uuid_v4(),
                                    title: text,
                                    created_at: now_iso8601_local(),
                                    order: insert_idx as i32,
                                    is_completed: false,
                                },
                            );
                            reindex_orders(&mut st.items);
                            st.row_heights_dirty = true;
                            st.todo_store.queue_save(st.items.clone(), TODO_DEBOUNCE_MS);
                            ensure_row_heights(st);
                            let vp = list_viewport(st);
                            let bottom_of_new: f32 =
                                st.cached_row_heights.iter().take(insert_idx + 1).sum();
                            if bottom_of_new > st.scroll_offset + vp.h {
                                st.scroll_offset = (bottom_of_new - vp.h).max(0.0);
                            }
                            clamp_scroll(st);
                        }
                        false
                    });
                    if blocked {
                        beep_warning();
                        record_step("Todo", "只读保护态拦截新建待办");
                        notify_storage_fault("todos.jsonl");
                    }
                    render_todo();
                }
                Some(id) => {
                    if text.is_empty() {
                        delete_todo_by_id(&id);
                        return;
                    }
                    enum EditRes {
                        None,
                        Updated,
                        Fault,
                    }
                    let res = TODO_STATE.with(|cell| {
                        if let Ok(mut guard) = cell.try_borrow_mut()
                            && let Some(st) = guard.as_mut()
                        {
                            if st.todo_store.has_read_fault() {
                                return EditRes::Fault;
                            }
                            if let Some(item) = st.items.iter_mut().find(|it| it.id == id) {
                                item.title = text;
                                st.row_heights_dirty = true;
                                st.todo_store.queue_save(st.items.clone(), TODO_DEBOUNCE_MS);
                                clamp_scroll(st);
                                return EditRes::Updated;
                            }
                        }
                        EditRes::None
                    });
                    match res {
                        EditRes::Updated => render_todo(),
                        EditRes::Fault => {
                            beep_warning();
                            record_step("Todo", "只读保护态拦截待办内容编辑");
                            notify_storage_fault("todos.jsonl");
                            render_todo();
                        }
                        EditRes::None => {}
                    }
                }
            }
        },
    );
}

fn ensure_class_registered() {
    TODO_REG.call_once(|| {
        register_window_class(TODO_CLASS, Some(todo_wnd_proc), true);
    });
}

unsafe extern "system" fn todo_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLOSE => {
            hide_todo_main_outside_borrow();
            LRESULT(0)
        }
        WM_SYSCOMMAND => {
            if (wparam.0 & 0xFFF0) == SC_MINIMIZE as usize {
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_SIZE => {
            if wparam.0 == SIZE_MINIMIZED as usize
                && IS_VISIBLE_ATOM.load(Ordering::Acquire)
                && !IS_EXPLICITLY_HIDING.load(Ordering::Acquire)
            {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                    let _ = PostMessageW(Some(hwnd), WM_APP_ENSURE_ZORDER, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            }
            LRESULT(0)
        }
        WM_SHOWWINDOW => {
            if wparam.0 == 0
                && IS_VISIBLE_ATOM.load(Ordering::Acquire)
                && !IS_EXPLICITLY_HIDING.load(Ordering::Acquire)
            {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_ENSURE_ZORDER, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_WINDOWPOSCHANGING => {
            if lparam.0 != 0
                && IS_VISIBLE_ATOM.load(Ordering::Acquire)
                && !IS_EXPLICITLY_HIDING.load(Ordering::Acquire)
            {
                let wp = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
                if (wp.flags.0 & SWP_HIDEWINDOW.0) != 0 {
                    wp.flags.0 &= !SWP_HIDEWINDOW.0;
                    unsafe {
                        let _ = PostMessageW(Some(hwnd), WM_APP_ENSURE_ZORDER, WPARAM(0), LPARAM(0));
                    }
                }
            }
            LRESULT(0)
        }
        WM_APP_ENSURE_ZORDER => {
            if !IS_VISIBLE_ATOM.load(Ordering::Acquire) {
                return LRESULT(0);
            }
            let pinned = IS_PINNED_ATOM.load(Ordering::Relaxed);
            ensure_window_above_desktop(hwnd, pinned);
            unsafe {
                let _ = SetTimer(Some(hwnd), TIMER_ZORDER_DELAY, 50, None);
            }
            LRESULT(0)
        }
        WM_PAINT => paint_window(hwnd, render_todo),
        WM_DISPLAYCHANGE => {
            unsafe {
                let _ = SetTimer(
                    Some(hwnd),
                    TIMER_DISPLAY_RECONCILE,
                    DISPLAY_RECONCILE_DEBOUNCE_MS,
                    None,
                );
            }
            LRESULT(0)
        }
        WM_TIMER => {
            let tid = wparam.0;
            if tid == TIMER_DISPLAY_RECONCILE {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_DISPLAY_RECONCILE);
                }
                reconcile_todo_bounds_for_current_displays(hwnd);
                return LRESULT(0);
            }
            if tid == TIMER_ZORDER_DELAY || tid == TIMER_WIND_RECHECK {
                unsafe {
                    let _ = KillTimer(Some(hwnd), tid);
                }
                if IS_VISIBLE_ATOM.load(Ordering::Acquire)
                    && !IS_EXPLICITLY_HIDING.load(Ordering::Acquire)
                {
                    let _ = ensure_window_above_desktop_if_covered(
                        hwnd,
                        IS_PINNED_ATOM.load(Ordering::Relaxed),
                    );
                }
                return LRESULT(0);
            }
            if tid == TIMER_PASSTHROUGH {
                if PREFERENCES_OPEN_ATOM.load(Ordering::Relaxed) || is_todo_edit_open() {
                    return LRESULT(0);
                }
                let change = TODO_STATE.with(|cell| {
                    let Ok(mut guard) = cell.try_borrow_mut() else {
                        return None;
                    };
                    let st = guard.as_mut()?;
                    if !st.layer.is_pass_through() || !st.is_visible || st.pressed.is_some() {
                        return None;
                    }
                    let title_h = st.gpu.content_metrics().title_bar_h;
                    let in_band = is_cursor_in_header_band(hwnd, title_h, st.dpi as f32 / 96.0);
                    if st.header_lifted != in_band {
                        st.header_lifted = in_band;
                        return Some((st.layer, in_band));
                    }
                    None
                });
                if let Some((layer, lifted)) = change {
                    sync_todo_layer_outside_borrow(hwnd, layer, lifted, false, false);
                    render_todo();
                }
                return LRESULT(0);
            }
            if tid == TIMER_ANIM {
                let keep_going = TODO_STATE.with(|cell| {
                    let Ok(mut guard) = cell.try_borrow_mut() else {
                        return false;
                    };
                    let Some(st) = guard.as_mut() else {
                        return false;
                    };
                    let dt = st.last_anim_tick.elapsed().as_secs_f32();
                    st.last_anim_tick = Instant::now();
                    let m1 = st.highlight_y.step(dt);
                    let m2 = st.highlight_h.step(dt);
                    let moving = m1 || m2;
                    if !moving {
                        st.anim_running = false;
                    }
                    moving
                });
                if !keep_going {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                    }
                }
                render_todo();
                return LRESULT(0);
            }
            if tid == TIMER_DRAG_SCROLL {
                let changed = TODO_STATE.with(|cell| {
                    let Ok(mut guard) = cell.try_borrow_mut() else {
                        return false;
                    };
                    let Some(st) = guard.as_mut() else {
                        return false;
                    };
                    let Some(last_y) = st
                        .drag
                        .as_ref()
                        .filter(|d| d.drag_active)
                        .map(|d| d.last_mouse_y_dip)
                    else {
                        return false;
                    };
                    let vp = list_viewport(st);
                    let step = compute_drag_scroll_step(last_y - vp.y, vp.h);
                    if step.abs() > 0.1 {
                        let before = st.scroll_offset;
                        st.scroll_offset += step;
                        clamp_scroll(st);
                        if (st.scroll_offset - before).abs() > 0.01 {
                            recompute_drag_target(st);
                            return true;
                        }
                    }
                    false
                });
                if changed {
                    render_todo();
                }
                return LRESULT(0);
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => {
            if should_block_owner_input() {
                return LRESULT(MA_NOACTIVATE as isize);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MOUSEWHEEL => {
            if should_block_owner_input() {
                return LRESULT(0);
            }
            let delta = ((wparam.0 >> 16) as u16 as i16) as f32;
            TODO_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    st.scroll_offset -= delta * 0.35;
                    clamp_scroll(st);
                    if st.drag.as_ref().is_none_or(|d| !d.drag_active) {
                        sync_hover_from_cursor(st);
                    }
                }
            });
            render_todo();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if should_block_owner_input() {
                return LRESULT(0);
            }
            track_mouse_leave(hwnd);

            let mut resize_plan: Option<(i32, i32)> = None;
            let mut cursor_resize = false;
            let mut need_draw = false;
            let mut start_drag_timer = false;
            let mut start_anim_timer = false;

            TODO_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return;
                };
                let Some(st) = guard.as_mut() else {
                    return;
                };

                if let Some((nw, nh, pw, ph)) = st.resize.compute_clamped(hwnd, st.dpi, MIN_W, MIN_H)
                {
                    if (nw - st.last_measured_width_dip).abs() >= 2.0 {
                        st.row_heights_dirty = true;
                    }
                    st.width_dip = nw;
                    st.height_dip = nh;
                    clamp_scroll(st);
                    if let Some(surf) = st.surface.as_mut() {
                        let _ = surf.ensure_sized(&st.gpu, pw as u32, ph as u32, st.dpi, RADIUS_WINDOW);
                    }
                    resize_plan = Some((pw, ph));
                    cursor_resize = true;
                    need_draw = true;
                    return;
                }

                let (mx, my) = lparam_point_dip(lparam, st.dpi);

                if st.drag.is_some() {
                    if let Some(d) = st.drag.as_mut() {
                        d.last_mouse_y_dip = my;
                        if !d.drag_active && (my - d.start_mouse_y_dip).abs() > 4.0 {
                            d.drag_active = true;
                            start_drag_timer = true;
                        }
                    }
                    if st.drag.as_ref().is_some_and(|d| d.drag_active) {
                        recompute_drag_target(st);
                        need_draw = true;
                    }
                    return;
                }

                let grip = RectF::new(st.width_dip - 14.0, st.height_dip - 14.0, 14.0, 14.0);
                cursor_resize = st.pressed.is_none() && !st.layer.is_pinned() && grip.contains(mx, my);

                let title_h = st.gpu.content_metrics().title_bar_h;
                let new_titlebar =
                    (0.0..=st.width_dip).contains(&mx) && (0.0..=title_h).contains(&my);
                let top_btns = top_button_rects(st.width_dip, title_h);
                let top_kinds = [
                    TodoTopBtn::Add,
                    TodoTopBtn::Pin,
                    TodoTopBtn::PassThrough,
                    TodoTopBtn::Close,
                ];
                let mut new_top = None;
                if new_titlebar {
                    for (&kind, rc) in top_kinds.iter().zip(top_btns.iter()) {
                        if rc.contains(mx, my) {
                            new_top = Some(kind);
                            break;
                        }
                    }
                }

                let (new_row, new_bullet_btn, new_del_btn) = hit_test_todo_row(st, mx, my);
                if let Some(row_idx) = new_row {
                    let vp = list_viewport(st);
                    let mut y = vp.y - st.scroll_offset;
                    for &h_prev in st.cached_row_heights.iter().take(row_idx) {
                        y += h_prev;
                    }
                    let rh = st.cached_row_heights[row_idx];
                    if st.hovered_row.is_none() {
                        st.highlight_y.snap(y);
                        st.highlight_h.snap(rh);
                    } else {
                        st.highlight_y.set_target(y);
                        st.highlight_h.set_target(rh);
                        if mark_anim_timer_needed(st) {
                            start_anim_timer = true;
                        }
                    }
                }

                if new_titlebar != st.hovered_titlebar
                    || new_top != st.hovered_top_btn
                    || new_row != st.hovered_row
                    || new_bullet_btn != st.hovered_bullet_btn
                    || new_del_btn != st.hovered_delete_btn
                {
                    st.hovered_titlebar = new_titlebar;
                    st.hovered_top_btn = new_top;
                    st.hovered_row = new_row;
                    st.hovered_bullet_btn = new_bullet_btn;
                    st.hovered_delete_btn = new_del_btn;
                    need_draw = true;
                }
            });

            if start_anim_timer {
                unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_ANIM, 8, None);
                }
            }
            if start_drag_timer {
                unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_DRAG_SCROLL, 20, None);
                }
            }
            if let Some((pw, ph)) = resize_plan {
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
            unsafe {
                let cur = LoadCursorW(None, if cursor_resize { IDC_SIZENWSE } else { IDC_ARROW })
                    .unwrap_or_default();
                SetCursor(Some(cur));
            }
            if need_draw {
                render_todo();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            TODO_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    st.hovered_titlebar = false;
                    st.hovered_row = None;
                    st.hovered_bullet_btn = false;
                    st.hovered_delete_btn = false;
                    st.hovered_top_btn = None;
                }
            });
            render_todo();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if should_block_owner_input() {
                return LRESULT(0);
            }
            enum DownAction {
                None,
                CapturePressed,
                DragWindow,
                StartResize,
                StartItemDrag,
            }
            let action = TODO_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return DownAction::None;
                };
                let Some(st) = guard.as_mut() else {
                    return DownAction::None;
                };
                let (mx, my) = lparam_point_dip(lparam, st.dpi);
                let prefs_open = PREFERENCES_OPEN_ATOM.load(Ordering::Relaxed);

                match try_capture_discrete_press(st, mx, my, prefs_open) {
                    DiscretePressHit::Captured => return DownAction::CapturePressed,
                    DiscretePressHit::Blocked => return DownAction::None,
                    DiscretePressHit::Miss => {}
                }

                let grip = RectF::new(st.width_dip - 14.0, st.height_dip - 14.0, 14.0, 14.0);
                if !st.layer.is_pinned() && grip.contains(mx, my) {
                    st.resize.begin(st.width_dip, st.height_dip);
                    return DownAction::StartResize;
                }

                let (hit_row, _, _) = hit_test_todo_row(st, mx, my);
                if let Some(row) = hit_row
                    && let Some(&ih) = st.cached_row_heights.get(row)
                {
                    let vp = list_viewport(st);
                    let row_top = vp.y - st.scroll_offset
                        + st.cached_row_heights.iter().take(row).sum::<f32>();
                    let grab_offset = (my - row_top).clamp(0.0, ih);
                    st.drag = Some(DragOrderState {
                        from_idx: row,
                        target_idx: row,
                        start_mouse_y_dip: my,
                        grab_offset_in_row: grab_offset,
                        drag_active: false,
                        drag_offset_y: (row_top - vp.y).max(0.0),
                        item_h: ih,
                        last_mouse_y_dip: my,
                    });
                    return DownAction::StartItemDrag;
                }

                let title_h = st.gpu.content_metrics().title_bar_h;
                if my <= title_h {
                    return DownAction::DragWindow;
                }
                DownAction::None
            });

            match action {
                DownAction::CapturePressed => {
                    set_window_capture(hwnd);
                    render_todo();
                }
                DownAction::StartResize | DownAction::StartItemDrag => set_window_capture(hwnd),
                DownAction::DragWindow => {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_DISPLAY_RECONCILE);
                    }
                    if begin_caption_drag_and_clamp_moved(hwnd) {
                        persist_bounds_and_layer_silent();
                    }
                }
                DownAction::None => {}
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if should_block_owner_input() {
                return LRESULT(0);
            }
            enum DblAct {
                None,
                CapturePressed,
                Edit(String),
                Create,
            }
            let act = TODO_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return DblAct::None;
                };
                let Some(st) = guard.as_mut() else {
                    return DblAct::None;
                };
                st.drag = None;
                st.pressed = None;
                let (mx, my) = lparam_point_dip(lparam, st.dpi);
                let prefs_open = PREFERENCES_OPEN_ATOM.load(Ordering::Relaxed);

                match try_capture_discrete_press(st, mx, my, prefs_open) {
                    DiscretePressHit::Captured => return DblAct::CapturePressed,
                    DiscretePressHit::Blocked => return DblAct::None,
                    DiscretePressHit::Miss => {}
                }

                if prefs_open || !list_viewport(st).contains(mx, my) {
                    return DblAct::None;
                }
                let (hit_row, _, _) = hit_test_todo_row(st, mx, my);
                match hit_row.and_then(|idx| st.items.get(idx).map(|it| it.id.clone())) {
                    Some(id) => DblAct::Edit(id),
                    None => DblAct::Create,
                }
            });
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_DRAG_SCROLL);
            }
            match act {
                DblAct::CapturePressed => {
                    set_window_capture(hwnd);
                    render_todo();
                }
                DblAct::Edit(id) => {
                    release_window_capture();
                    open_editor_for(Some(id));
                }
                DblAct::Create => {
                    release_window_capture();
                    open_editor_for(None);
                }
                DblAct::None => release_window_capture(),
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if should_block_owner_input() {
                return LRESULT(0);
            }
            enum UpAction {
                None,
                Redraw,
                NewTodo,
                TogglePin(LayerState),
                TogglePass(LayerState, bool),
                Hide,
                ToggleComplete(usize),
                Delete(usize),
            }
            let (was_resizing, had_active_drag, drag_blocked_by_fault, up_action) = TODO_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return (false, false, false, UpAction::None);
                };
                let Some(st) = guard.as_mut() else {
                    return (false, false, false, UpAction::None);
                };
                let (mx, my) = lparam_point_dip(lparam, st.dpi);

                if let Some(pressed) = st.pressed.take() {
                    let act = match pressed {
                        TodoPressed::Top(kind) => {
                            let title_h = st.gpu.content_metrics().title_bar_h;
                            let top_btns = top_button_rects(st.width_dip, title_h);
                            let idx = match kind {
                                TodoTopBtn::Add => 0,
                                TodoTopBtn::Pin => 1,
                                TodoTopBtn::PassThrough => 2,
                                TodoTopBtn::Close => 3,
                            };
                            if top_btns[idx].contains(mx, my) {
                                match kind {
                                    TodoTopBtn::Add => {
                                        if PREFERENCES_OPEN_ATOM.load(Ordering::Relaxed) {
                                            UpAction::Redraw
                                        } else {
                                            UpAction::NewTodo
                                        }
                                    }
                                    TodoTopBtn::Pin => {
                                        st.layer.toggle_pinned();
                                        if !st.layer.is_pass_through() {
                                            st.header_lifted = false;
                                        }
                                        IS_PINNED_ATOM
                                            .store(st.layer.is_pinned(), Ordering::Relaxed);
                                        UpAction::TogglePin(st.layer)
                                    }
                                    TodoTopBtn::PassThrough => {
                                        st.layer.toggle_pass_through();
                                        st.header_lifted = st.layer.is_pass_through();
                                        IS_PINNED_ATOM
                                            .store(st.layer.is_pinned(), Ordering::Relaxed);
                                        UpAction::TogglePass(st.layer, st.header_lifted)
                                    }
                                    TodoTopBtn::Close => UpAction::Hide,
                                }
                            } else {
                                UpAction::Redraw
                            }
                        }
                        TodoPressed::Bullet(row) => {
                            let (hr, hb, _) = hit_test_todo_row(st, mx, my);
                            if hr == Some(row) && hb {
                                UpAction::ToggleComplete(row)
                            } else {
                                UpAction::Redraw
                            }
                        }
                        TodoPressed::Delete(row) => {
                            let (hr, _, hd) = hit_test_todo_row(st, mx, my);
                            if hr == Some(row) && hd {
                                UpAction::Delete(row)
                            } else {
                                UpAction::Redraw
                            }
                        }
                    };
                    return (false, false, false, act);
                }

                let was_r = st.resize.finish();
                if was_r {
                    st.row_heights_dirty = true;
                }
                let mut active_drag = false;
                let mut drag_blocked_by_fault = false;
                if let Some(d) = st.drag.take()
                    && d.drag_active
                {
                    active_drag = true;
                    if st.todo_store.has_read_fault() {
                        drag_blocked_by_fault = true;
                    } else if d.from_idx != d.target_idx
                        && d.from_idx < st.items.len()
                        && d.target_idx < st.items.len()
                    {
                        let item = st.items.remove(d.from_idx);
                        st.items.insert(d.target_idx, item);
                        reindex_orders(&mut st.items);
                        st.row_heights_dirty = true;
                        st.todo_store.queue_save(st.items.clone(), TODO_DEBOUNCE_MS);
                    }
                }
                (was_r, active_drag, drag_blocked_by_fault, UpAction::None)
            });
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_DRAG_SCROLL);
            }
            release_window_capture();
            if was_resizing {
                persist_bounds_and_layer_silent();
            }
            if drag_blocked_by_fault {
                beep_warning();
                record_step("Todo", "只读保护态拦截待办拖拽排序");
                notify_storage_fault("todos.jsonl");
            }
            match up_action {
                UpAction::NewTodo => {
                    render_todo();
                    open_editor_for(None);
                }
                UpAction::TogglePin(layer) => {
                    sync_todo_layer_outside_borrow(hwnd, layer, false, false, false);
                    if !layer.is_pass_through() {
                        unsafe {
                            let _ = KillTimer(Some(hwnd), TIMER_PASSTHROUGH);
                        }
                    }
                    persist_layer_only_silent();
                    render_todo();
                }
                UpAction::TogglePass(layer, lifted) => {
                    sync_todo_layer_outside_borrow(hwnd, layer, lifted, false, false);
                    unsafe {
                        if layer.is_pass_through() {
                            let _ = SetTimer(Some(hwnd), TIMER_PASSTHROUGH, 40, None);
                        } else {
                            let _ = KillTimer(Some(hwnd), TIMER_PASSTHROUGH);
                        }
                    }
                    persist_layer_only_silent();
                    render_todo();
                }
                UpAction::Hide => hide_todo_main_outside_borrow(),
                UpAction::ToggleComplete(idx) => toggle_todo_completed_at(idx),
                UpAction::Delete(idx) => delete_todo_at(idx),
                UpAction::Redraw => render_todo(),
                UpAction::None => {
                    if had_active_drag || was_resizing {
                        render_todo();
                    }
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let (was_resizing, need_redraw) = TODO_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return (false, false);
                };
                let Some(st) = guard.as_mut() else {
                    return (false, false);
                };
                let was_r = st.resize.finish();
                if was_r {
                    st.row_heights_dirty = true;
                }
                let was_d = st.drag.take().is_some_and(|d| d.drag_active);
                let was_p = st.pressed.take().is_some();
                (was_r, was_r || was_d || was_p)
            });
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_DRAG_SCROLL);
            }
            if was_resizing {
                persist_bounds_and_layer_silent();
            }
            if need_redraw {
                render_todo();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if IS_PROGRAMMATIC_MOVING.load(Ordering::Acquire) {
                return LRESULT(0);
            }
            let cur_size = TODO_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|st| (st.width_dip, st.height_dip)))
            });
            if let Some((w_dip, h_dip)) = cur_size
                && let Some((new_dpi, pw, ph)) =
                    apply_wm_dpichanged(hwnd, wparam, lparam, w_dip, h_dip)
            {
                TODO_STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                    {
                        st.dpi = new_dpi;
                        if let Some(surf) = st.surface.as_mut() {
                            let _ = surf.ensure_sized(&st.gpu, pw, ph, new_dpi, RADIUS_WINDOW);
                        }
                    }
                });
                render_todo();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_DISPLAY_RECONCILE);
            }
            TODO_HWND_RAW.store(0, Ordering::Relaxed);
            IS_VISIBLE_ATOM.store(false, Ordering::Release);
            TODO_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(mut st) = guard.take()
                {
                    let _ = st.todo_store.flush();
                    if let Some(mut surf) = st.surface.take() {
                        surf.release_buffers(&st.gpu);
                    }
                }
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
