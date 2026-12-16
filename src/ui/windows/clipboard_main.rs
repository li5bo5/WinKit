use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, ID2D1Bitmap1, ID2D1DeviceContext,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_DOWN, VK_RETURN, VK_TAB, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GWL_EXSTYLE, GetCursorPos, GetForegroundWindow,
    GetWindowLongPtrW, HWND_TOPMOST, IDC_ARROW, IDC_SIZENWSE, IsWindow, KillTimer, LoadCursorW,
    MA_NOACTIVATE, PostMessageW, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetCursor, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CAPTURECHANGED, WM_CHAR,
    WM_CLOSE, WM_DEADCHAR, WM_DESTROY, WM_DPICHANGED, WM_IME_CHAR, WM_IME_COMPOSITION,
    WM_IME_ENDCOMPOSITION, WM_IME_NOTIFY, WM_IME_REQUEST, WM_IME_SETCONTEXT,
    WM_IME_STARTCOMPOSITION, WM_INPUTLANGCHANGE, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETFOCUS, WM_TIMER, WM_UNICHAR, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::domain::clipboard_policy::{
    add_clipboard_item, clear_unpinned_items, enforce_max_text_capacity, filter_clipboard_items,
    plan_image_cleanup_ids, promote_unpinned_text_to_top, sort_on_load, toggle_pin_item,
};
use crate::domain::model::{AppSettings, ClipboardItem};
use crate::domain::text_limit::limit_search_text;
use crate::domain::window_layout::compute_popup_position;
use crate::platform::clipboard_io::{
    ClipboardReadStatus, SelfPasteGuard, current_clipboard_sequence, restore_focus_and_paste,
    set_image_png_file_fast, set_text_fast, try_acquire_paste_flow,
    try_read_image_bgra_from_clipboard, try_read_non_blocking, try_read_text_only_non_blocking,
    wait_left_mouse_up,
};
use crate::platform::hooks::set_clipboard_popup_state;
use crate::platform::media_crypto::{
    cleanup_orphan_png_files, load_png_batch_as_d2d_bitmaps, process_and_save_bgra_image,
    safe_delete_item_files,
};
use crate::platform::rich_input::{
    EditKind, WindowlessRichEdit, compute_single_line_centered_rect_px, finish_ime_message,
};
use crate::platform::theme_sys::ThemePalette;
use crate::platform::win_layer::{
    force_set_foreground_window, is_deactivated_to_external, is_explorer_renaming,
    is_external_process_window, monitor_work_area_for_point_px, now_epoch_secs, now_iso8601_local,
    record_step,
};
use crate::storage::jsonl::DebouncedJsonLinesStorage;
use crate::storage::paths::AppPaths;
use crate::ui::backdrop::apply_window_backdrop;
use crate::ui::gpu::{ContentTypography, SharedGpu};
use crate::ui::surface::WindowSurface;
use crate::ui::tokens::{
    EmptyGlyph, H_PAD, RADIUS_WINDOW, draw_icon_close, draw_icon_pin, draw_icon_search,
};
use crate::ui::widgets::{
    RectF, draw_empty_state, draw_hairline_separator, draw_icon_btn_bg, draw_input_frame,
    draw_resize_grip, draw_rounded_bitmap, draw_row_highlight, draw_selection_pill, draw_text,
    draw_thin_scrollbar, draw_window_shell,
};
use crate::ui::windows::window_shell::{
    ResizeSession, apply_wm_dpichanged, beep_warning, begin_caption_drag_and_clamp,
    cursor_client_dip, is_screen_point_outside_window, lparam_point_dip, lparam_point_px,
    notify_storage_fault, paint_window, register_window_class, release_window_capture,
    set_window_capture, sync_window_dpi_size, track_mouse_leave,
};

const CLIP_CLASS: PCWSTR = w!("WinKit_ClipboardWindow_v3");
const DEFAULT_W: f32 = 300.0;
const DEFAULT_H: f32 = 420.0;
const MIN_H: f32 = 300.0;
const SEARCH_PAD_LEFT: f32 = 22.0;
const SEARCH_PAD_RIGHT: f32 = 7.0;
const BOTTOM_GRIP_H: f32 = 14.0;
const CLIP_DEBOUNCE_MS: u64 = 500;
const CLIP_CLEAR_DEBOUNCE_MS: u64 = 200;
const MIN_UNPINNED_VP_H: f32 = 56.0;

const TIMER_POLL_CLIPBOARD: usize = 201;
const TIMER_CLEANUP_INIT: usize = 202;
const TIMER_CLEANUP_PERIODIC: usize = 203;
const TIMER_CARET: usize = 204;

const WM_APP_NEW_CLIP_ITEM: u32 = WM_APP + 21;
const WM_APP_CLEANUP_REMOVE_IDS: u32 = WM_APP + 22;
const WM_APP_HIDE_AFTER_PASTE: u32 = WM_APP + 23;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowBtn {
    Pin,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopBtn {
    PinWindow,
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ClipPressed {
    Top(TopBtn),
    RowAction(String, RowBtn),
}

static CLIP_HWND_RAW: AtomicIsize = AtomicIsize::new(0);
static CLIP_NO_ACTIVATE_ATOM: AtomicBool = AtomicBool::new(false);
static CLEANUP_RUNNING: AtomicBool = AtomicBool::new(false);
static PENDING_NEW_ITEMS: Mutex<Vec<ClipboardItem>> = Mutex::new(Vec::new());
static PENDING_CLEANUP_IDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn clipboard_window_hwnd() -> HWND {
    HWND(CLIP_HWND_RAW.load(Ordering::Relaxed) as *mut c_void)
}

struct ClipboardState {
    hwnd: HWND,
    dpi: u32,
    width_dip: f32,
    height_dip: f32,
    settings: AppSettings,
    palette: ThemePalette,
    paths: AppPaths,

    gpu: Rc<SharedGpu>,
    surface: Option<WindowSurface>,
    storage: Arc<DebouncedJsonLinesStorage<ClipboardItem>>,
    paste_guard: Arc<SelfPasteGuard>,

    items: Vec<ClipboardItem>,
    filtered_indices: Vec<usize>,
    thumb_cache: HashMap<String, ID2D1Bitmap1>,
    thumb_failed: HashSet<String>,
    thumb_cache_epoch: u64,
    search: WindowlessRichEdit,
    search_keyword: String,

    is_visible: bool,
    is_pinned_window: bool,
    no_activate_mode: bool,
    search_focused: bool,
    last_target_hwnd: HWND,
    last_handled_seq: u32,
    image_extracting: bool,

    selected_visible_idx: usize,
    hovered_titlebar: bool,
    hovered_visible_idx: Option<usize>,
    hovered_row_btn: Option<RowBtn>,
    hovered_top_btn: Option<TopBtn>,
    pressed: Option<ClipPressed>,
    scroll_offset: f32,
    user_resized: bool,
    resize: ResizeSession,
}

static CLIP_REG: Once = Once::new();

thread_local! {
    static CLIP_STATE: RefCell<Option<ClipboardState>> = const { RefCell::new(None) };
}

pub fn init_clipboard_window(
    gpu: Rc<SharedGpu>,
    settings: AppSettings,
    palette: ThemePalette,
    paths: AppPaths,
    storage: Arc<DebouncedJsonLinesStorage<ClipboardItem>>,
    paste_guard: Arc<SelfPasteGuard>,
) -> HWND {
    ensure_class_registered();

    let init_m = gpu.content_metrics();
    let init_w_dip = DEFAULT_W.max(init_m.clip_min_w);
    let init_dpi = unsafe { GetDpiForSystem().max(96) };
    let init_scale = init_dpi as f32 / 96.0;
    let init_w = (init_w_dip * init_scale).round() as i32;
    let init_h = (DEFAULT_H * init_scale).round() as i32;

    let hwnd = unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLIP_CLASS,
            w!("WinKit 剪贴板"),
            WS_POPUP,
            -32000,
            -32000,
            init_w,
            init_h,
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("创建 ClipboardWindow 失败")
    };

    let dpi = sync_window_dpi_size(hwnd, init_w_dip, DEFAULT_H, init_dpi);
    let scale = dpi as f32 / 96.0;
    let search_rc = search_inner_rect_px(init_w_dip, scale, init_m);
    let search = WindowlessRichEdit::new(
        hwnd,
        EditKind::SingleLineSearch { max_chars: 9 },
        0x6100,
        search_rc,
        dpi,
        init_m.search_font,
        400,
        palette.is_dark,
    )
    .expect("创建剪贴板搜索框失败");

    let mut items = storage.load().items;
    if storage.has_read_fault() {
        notify_storage_fault("clipboard.jsonl");
    }
    let demoted_old_pins = sort_on_load(&mut items);
    let evicted = enforce_max_text_capacity(&mut items, settings.paste_max_items);
    if demoted_old_pins || !evicted.is_empty() {
        let _ = storage.save_sync(&items);
    }

    let init_gpu_epoch = gpu.device_epoch();
    let surface = WindowSurface::new(&gpu, hwnd).ok();
    let monitoring = settings.paste_enable_monitoring;
    let init_seq = current_clipboard_sequence();
    let filtered_indices = (0..items.len()).collect();

    CLIP_HWND_RAW.store(hwnd.0 as isize, Ordering::Relaxed);
    CLIP_STATE.with(|cell| {
        *cell.borrow_mut() = Some(ClipboardState {
            hwnd,
            dpi,
            width_dip: init_w_dip,
            height_dip: DEFAULT_H,
            settings,
            palette,
            paths,
            gpu,
            surface,
            storage,
            paste_guard,
            items,
            filtered_indices,
            thumb_cache: HashMap::new(),
            thumb_failed: HashSet::new(),
            thumb_cache_epoch: init_gpu_epoch,
            search,
            search_keyword: String::new(),
            is_visible: false,
            is_pinned_window: false,
            no_activate_mode: false,
            search_focused: false,
            last_target_hwnd: HWND::default(),
            last_handled_seq: init_seq,
            image_extracting: false,
            selected_visible_idx: 0,
            hovered_titlebar: false,
            hovered_visible_idx: None,
            hovered_row_btn: None,
            hovered_top_btn: None,
            pressed: None,
            scroll_offset: 0.0,
            user_resized: false,
            resize: ResizeSession::new(),
        });
    });

    unsafe {
        if monitoring {
            let _ = SetTimer(Some(hwnd), TIMER_POLL_CLIPBOARD, 400, None);
        }
        let _ = SetTimer(Some(hwnd), TIMER_CLEANUP_INIT, 10_000, None);
        let _ = SetTimer(Some(hwnd), TIMER_CLEANUP_PERIODIC, 12 * 3600 * 1000, None);
    }
    hwnd
}

pub fn toggle_clipboard_window() {
    let visible = CLIP_STATE.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.is_visible))
            .unwrap_or(false)
    });
    if visible {
        hide_clipboard_window();
    } else {
        show_clipboard_at_mouse();
    }
}

fn show_clipboard_at_mouse() {
    poll_clipboard_tick();
    let fg = unsafe { GetForegroundWindow() };
    let no_act = is_explorer_renaming(fg);
    let mut cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cursor);
    }
    let (work, scale) = monitor_work_area_for_point_px(cursor);
    let target_dpi = (scale * 96.0).round().max(96.0) as u32;

    let plan = CLIP_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        st.last_target_hwnd = fg;
        st.no_activate_mode = no_act;
        st.is_visible = true;
        st.dpi = target_dpi;
        st.selected_visible_idx = 0;
        st.hovered_titlebar = false;
        st.hovered_top_btn = None;
        st.hovered_visible_idx = None;
        st.hovered_row_btn = None;
        st.pressed = None;
        st.search_focused = !no_act;
        if !st.settings.paste_remember_scroll_position {
            st.scroll_offset = 0.0;
        }
        if !st.search_keyword.is_empty() {
            st.search_keyword.clear();
            st.search.set_text("", true);
            rebuild_filtered_indices(st);
        }

        let m = st.gpu.content_metrics();
        st.width_dip = if st.user_resized {
            st.width_dip.max(m.clip_min_w)
        } else {
            DEFAULT_W.max(m.clip_min_w)
        };
        let pw = (st.width_dip * scale).round() as i32;
        let ph = (st.height_dip * scale).round() as i32;
        let offset_px = (10.0 * scale).round() as i32;
        let (x, y) = compute_popup_position(cursor.x, cursor.y, offset_px, pw, ph, work, scale);

        st.search.set_font_dip(m.search_font);
        let sr = search_inner_rect_px(st.width_dip, scale, m);
        st.search.set_bounds_and_theme(sr, target_dpi, st.palette.is_dark);
        clamp_scroll(st);
        if let Some(surf) = st.surface.as_mut() {
            let _ = surf.ensure_sized(&st.gpu, pw as u32, ph as u32, target_dpi, RADIUS_WINDOW);
        }
        Some((st.hwnd, x, y, pw, ph, st.palette.is_dark))
    });

    let Some((hwnd, x, y, pw, ph, is_dark)) = plan else {
        return;
    };

    CLIP_NO_ACTIVATE_ATOM.store(no_act, Ordering::Release);
    set_clipboard_popup_state(true, no_act.then_some(fg));
    apply_no_activate_style(hwnd, no_act);
    apply_window_backdrop(hwnd, is_dark);
    render_clipboard();

    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            pw,
            ph,
            SWP_FRAMECHANGED | SWP_NOACTIVATE,
        );
        if no_act {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = force_set_foreground_window(hwnd);
            let _ = SetFocus(Some(hwnd));
            let _ = SetTimer(Some(hwnd), TIMER_CARET, 280, None);
        }
    }
    if !no_act {
        CLIP_STATE.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && let Some(st) = guard.as_mut()
            {
                st.search_focused = true;
                st.search.set_focus(true);
            }
        });
        render_clipboard();
    }
}

pub fn hide_clipboard_window() {
    let hwnd = CLIP_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        if !st.is_visible {
            return None;
        }
        st.is_visible = false;
        st.is_pinned_window = false;
        st.no_activate_mode = false;
        st.search_focused = false;
        st.hovered_titlebar = false;
        st.hovered_top_btn = None;
        st.hovered_visible_idx = None;
        st.hovered_row_btn = None;
        st.pressed = None;
        st.search.set_focus(false);
        st.thumb_cache.clear();
        if let Some(surf) = st.surface.as_mut() {
            surf.release_buffers(&st.gpu);
        }
        Some(st.hwnd)
    });

    let Some(hwnd) = hwnd else { return };
    CLIP_NO_ACTIVATE_ATOM.store(false, Ordering::Release);
    set_clipboard_popup_state(false, None);
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_CARET);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

pub fn handle_clipboard_escape() {
    let cleared_search = CLIP_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(st) = guard.as_mut() else {
            return false;
        };
        if !st.is_visible {
            return false;
        }
        if !st.search_keyword.is_empty() {
            st.search_keyword.clear();
            st.search.set_text("", true);
            rebuild_filtered_indices(st);
            st.selected_visible_idx = 0;
            st.scroll_offset = 0.0;
            return true;
        }
        false
    });

    if cleared_search {
        promote_out_of_no_activate();
        render_clipboard();
    } else {
        hide_clipboard_window();
    }
}

pub fn handle_clipboard_global_mouse_down(screen_x: i32, screen_y: i32) {
    let should_hide = CLIP_STATE.with(|cell| {
        let Ok(guard) = cell.try_borrow() else {
            return false;
        };
        let Some(st) = guard.as_ref() else {
            return false;
        };
        if !st.is_visible || st.is_pinned_window {
            return false;
        }
        is_screen_point_outside_window(st.hwnd, screen_x, screen_y)
    });
    if should_hide {
        hide_clipboard_window();
    }
}

pub fn handle_clipboard_no_activate_nav(vk: u32) {
    if vk == u32::from(VK_RETURN.0) {
        let vis_idx = CLIP_STATE.with(|cell| {
            cell.try_borrow()
                .ok()
                .and_then(|g| g.as_ref().map(|s| s.selected_visible_idx))
        });
        if let Some(idx) = vis_idx {
            paste_visible_item(idx, false);
        }
        return;
    }

    let moved = CLIP_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(st) = guard.as_mut() else {
            return false;
        };
        let vis_len = st.filtered_indices.len();
        if vis_len == 0 {
            return false;
        }
        if vk == u32::from(VK_UP.0) {
            st.selected_visible_idx = st.selected_visible_idx.saturating_sub(1);
            st.hovered_visible_idx = None;
            st.hovered_row_btn = None;
            ensure_selected_visible(st);
            true
        } else if vk == u32::from(VK_DOWN.0) {
            st.selected_visible_idx = (st.selected_visible_idx + 1).min(vis_len - 1);
            st.hovered_visible_idx = None;
            st.hovered_row_btn = None;
            ensure_selected_visible(st);
            true
        } else {
            false
        }
    });
    if moved {
        render_clipboard();
    }
}

pub fn handle_clipboard_no_activate_lost() {
    let action = CLIP_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        if !st.is_visible || !st.no_activate_mode {
            return None;
        }
        if st.is_pinned_window {
            st.no_activate_mode = false;
            Some((st.hwnd, false))
        } else {
            Some((st.hwnd, true))
        }
    });
    let Some((hwnd, should_hide)) = action else {
        return;
    };
    if should_hide {
        hide_clipboard_window();
    } else {
        CLIP_NO_ACTIVATE_ATOM.store(false, Ordering::Release);
        set_clipboard_popup_state(true, None);
        apply_no_activate_style(hwnd, false);
        render_clipboard();
    }
}

fn sync_clipboard_width_for_metrics(
    st: &mut ClipboardState,
    m: ContentTypography,
    scale: f32,
) -> Option<(i32, i32)> {
    let target_w = if st.user_resized {
        st.width_dip.max(m.clip_min_w)
    } else {
        DEFAULT_W.max(m.clip_min_w)
    };
    if (target_w - st.width_dip).abs() < 0.5 {
        return None;
    }
    st.width_dip = target_w;
    if st.is_visible {
        let pw = (st.width_dip * scale).round().max(1.0) as i32;
        let ph = (st.height_dip * scale).round().max(1.0) as i32;
        if let Some(surf) = st.surface.as_mut() {
            let _ = surf.ensure_sized(&st.gpu, pw as u32, ph as u32, st.dpi, RADIUS_WINDOW);
        }
        Some((pw, ph))
    } else {
        None
    }
}

pub fn update_clipboard_theme(palette: ThemePalette) {
    let info = CLIP_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        st.palette = palette;
        let m = st.gpu.content_metrics();
        let scale = st.dpi as f32 / 96.0;
        let resize_phys = sync_clipboard_width_for_metrics(st, m, scale);
        st.search.set_font_dip(m.search_font);
        st.search.set_bounds_and_theme(
            search_inner_rect_px(st.width_dip, scale, m),
            st.dpi,
            palette.is_dark,
        );
        clamp_scroll(st);
        Some((st.hwnd, st.is_visible, resize_phys))
    });
    if let Some((hwnd, is_visible, resize_phys)) = info {
        if let Some((pw, ph)) = resize_phys {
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
        apply_window_backdrop(hwnd, palette.is_dark);
        if is_visible {
            render_clipboard();
        }
    }
}

pub fn apply_clipboard_settings(settings: AppSettings, palette: ThemePalette) {
    let info = CLIP_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        let old_monitoring = st.settings.paste_enable_monitoring;
        st.settings = settings;
        st.palette = palette;
        let evicted = enforce_max_text_capacity(&mut st.items, st.settings.paste_max_items);
        if !evicted.is_empty() {
            rebuild_filtered_indices(st);
            let vis_len = st.filtered_indices.len();
            st.selected_visible_idx = if vis_len == 0 {
                0
            } else {
                st.selected_visible_idx.min(vis_len - 1)
            };
            st.hovered_visible_idx = None;
            st.hovered_row_btn = None;
        }
        let save_job = (!evicted.is_empty()).then(|| (Arc::clone(&st.storage), st.items.clone()));
        let m = st.gpu.content_metrics();
        let scale = st.dpi as f32 / 96.0;
        let resize_phys = sync_clipboard_width_for_metrics(st, m, scale);
        st.search.set_font_dip(m.search_font);
        st.search.set_bounds_and_theme(
            search_inner_rect_px(st.width_dip, scale, m),
            st.dpi,
            palette.is_dark,
        );
        clamp_scroll(st);
        Some((
            st.hwnd,
            st.is_visible,
            old_monitoring,
            st.settings.paste_enable_monitoring,
            save_job,
            resize_phys,
        ))
    });

    if let Some((hwnd, is_visible, old_mon, new_mon, save_job, resize_phys)) = info {
        if let Some((storage, items)) = save_job {
            let _ = storage.save_sync(&items);
        }
        if let Some((pw, ph)) = resize_phys {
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
        if old_mon != new_mon {
            unsafe {
                if new_mon {
                    let _ = SetTimer(Some(hwnd), TIMER_POLL_CLIPBOARD, 400, None);
                } else {
                    let _ = KillTimer(Some(hwnd), TIMER_POLL_CLIPBOARD);
                }
            }
        }
        apply_window_backdrop(hwnd, palette.is_dark);
        if is_visible {
            render_clipboard();
        }
        trigger_background_image_cleanup();
    }
}

fn schedule_image_files_delete_after_flush(
    storage: Arc<DebouncedJsonLinesStorage<ClipboardItem>>,
    paths: AppPaths,
    removed_images: Vec<ClipboardItem>,
    wait_ms: u64,
) {
    if removed_images.is_empty() || storage.has_read_fault() {
        return;
    }
    thread::spawn(move || {
        if wait_ms > 0 {
            thread::sleep(Duration::from_millis(wait_ms));
        }
        if !storage.has_read_fault() && storage.flush().is_ok() {
            for old in removed_images {
                safe_delete_item_files(&paths, &old);
            }
        }
    });
}

pub fn clear_unpinned_clipboard_items() -> bool {
    let post = CLIP_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        if st.storage.has_read_fault() {
            notify_storage_fault("clipboard.jsonl");
            return None;
        }
        let removed = clear_unpinned_items(&mut st.items);
        rebuild_filtered_indices(st);
        let mut files_to_delete: Vec<ClipboardItem> = Vec::new();
        for old in removed {
            if old.is_image() {
                st.thumb_cache.remove(&old.id);
                files_to_delete.push(old);
            }
        }
        st.thumb_failed.clear();
        st.selected_visible_idx = 0;
        st.hovered_visible_idx = None;
        st.hovered_row_btn = None;
        st.scroll_offset = 0.0;
        st.paste_guard.clear_last_captured_if_matches(None);
        st.paste_guard.clear_last_captured_image_if_matches(None);
        st.storage
            .queue_save(st.items.clone(), CLIP_CLEAR_DEBOUNCE_MS);
        Some((
            Arc::clone(&st.storage),
            st.paths.clone(),
            files_to_delete,
            st.is_visible,
        ))
    });
    if let Some((storage, paths, files_to_delete, need_draw)) = post {
        record_step("Clipboard", "已清空普通剪贴板历史（保留置顶）");
        schedule_image_files_delete_after_flush(
            storage,
            paths,
            files_to_delete,
            CLIP_CLEAR_DEBOUNCE_MS + 30,
        );
        if need_draw {
            render_clipboard();
        }
        true
    } else {
        false
    }
}

pub fn flush_clipboard_storage() {
    CLIP_STATE.with(|cell| {
        if let Ok(guard) = cell.try_borrow()
            && let Some(st) = guard.as_ref()
        {
            let _ = st.storage.flush();
        }
    });
}

fn trigger_background_image_cleanup() {
    if CLEANUP_RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let snapshot = CLIP_STATE.with(|cell| {
        cell.try_borrow().ok().and_then(|g| {
            let st = g.as_ref()?;
            // 读熔断态严禁启动后台清理，防止空内存列表误删磁盘历史图片
            if st.storage.has_read_fault() {
                return None;
            }
            let image_items: Vec<ClipboardItem> =
                st.items.iter().filter(|i| i.is_image()).cloned().collect();
            Some((
                st.hwnd.0 as isize,
                st.paths.clone(),
                image_items,
                st.settings.clipboard_image_retention_days,
                st.settings.clipboard_image_max_storage_mb,
            ))
        })
    });
    let Some((hwnd_raw, paths, image_items, days, max_mb)) = snapshot else {
        CLEANUP_RUNNING.store(false, Ordering::Release);
        return;
    };

    thread::spawn(move || {
        let remove_ids = plan_image_cleanup_ids(&image_items, now_epoch_secs(), days, max_mb);
        let _ = cleanup_orphan_png_files(&paths, &image_items);

        if !remove_ids.is_empty() {
            if let Ok(mut q) = PENDING_CLEANUP_IDS.lock() {
                q.extend(remove_ids);
            }
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut c_void)),
                    WM_APP_CLEANUP_REMOVE_IDS,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        CLEANUP_RUNNING.store(false, Ordering::Release);
    });
}

fn paste_visible_item(visible_idx: usize, from_mouse_click: bool) {
    let Some(flow_guard) = try_acquire_paste_flow() else {
        return;
    };

    let plan = CLIP_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        let orig_idx = *st.filtered_indices.get(visible_idx)?;
        let item = st.items.get(orig_idx)?.clone();

        let mut need_redraw = false;
        if st.settings.paste_move_to_top_on_use
            && promote_unpinned_text_to_top(&mut st.items, &item.id, &now_iso8601_local())
        {
            rebuild_filtered_indices(st);
            st.storage.queue_save(st.items.clone(), CLIP_DEBOUNCE_MS);
            if let Some(new_vis_idx) = st
                .filtered_indices
                .iter()
                .position(|&idx| st.items[idx].id == item.id)
            {
                st.selected_visible_idx = new_vis_idx;
            }
            if st.is_pinned_window {
                clamp_scroll(st);
                if from_mouse_click {
                    sync_hover_from_cursor(st);
                }
                need_redraw = true;
            } else {
                st.scroll_offset = 0.0;
            }
        }

        Some((
            item,
            st.paths.clone(),
            st.hwnd.0 as isize,
            st.is_pinned_window,
            st.no_activate_mode,
            st.last_target_hwnd,
            Arc::clone(&st.paste_guard),
            need_redraw,
        ))
    });
    let Some((
        item,
        paths,
        clip_hwnd_raw,
        is_pinned_win,
        no_activate,
        target_hwnd,
        guard,
        need_redraw,
    )) = plan
    else {
        return;
    };

    if need_redraw {
        render_clipboard();
    }

    let defer_hide_to_bg = !is_pinned_win && from_mouse_click && no_activate;
    if !is_pinned_win && !defer_hide_to_bg {
        hide_clipboard_window();
    }

    let target_raw = target_hwnd.0 as isize;
    thread::spawn(move || {
        let _flow = flow_guard;
        let _scope = guard.begin_scope();

        if defer_hide_to_bg {
            wait_left_mouse_up();
            let h = HWND(clip_hwnd_raw as *mut c_void);
            if unsafe { IsWindow(Some(h)).as_bool() } {
                unsafe {
                    let _ = PostMessageW(Some(h), WM_APP_HIDE_AFTER_PASTE, WPARAM(0), LPARAM(0));
                }
            }
            thread::sleep(Duration::from_millis(20));
        }

        let wrote = if item.is_image() {
            if let Some(hash) = item.image_hash.as_deref() {
                guard.notify_upcoming_content(hash);
            }
            item.image_path
                .as_deref()
                .and_then(|p| paths.resolve_clipboard_image_path(p))
                .map(|resolved| set_image_png_file_fast(&resolved, 3, 25))
                .unwrap_or(false)
        } else {
            let txt = item.content.as_deref().unwrap_or("");
            guard.notify_upcoming_content(txt);
            set_text_fast(txt, false, 5, 10)
        };
        if wrote {
            guard.record_self_sequence(
                current_clipboard_sequence(),
                if item.is_text() {
                    item.content.as_deref()
                } else {
                    None
                },
                if item.is_image() {
                    item.image_hash.as_deref()
                } else {
                    None
                },
            );
            let pasted = restore_focus_and_paste(HWND(target_raw as *mut c_void), no_activate);
            record_step(
                "Clipboard",
                if pasted {
                    "已回填剪贴板条目至目标窗口"
                } else {
                    "已写入剪贴板（目标窗口已失焦/失效，跳过自动粘贴）"
                },
            );
        } else {
            record_step("Clipboard", "回填写入系统剪贴板失败（剪贴板可能持续被外部占用）");
        }
    });
}

fn promote_out_of_no_activate() {
    let info = CLIP_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        let was = st.no_activate_mode;
        st.no_activate_mode = false;
        Some((st.hwnd, was))
    });
    let Some((hwnd, was)) = info else { return };
    if was {
        CLIP_NO_ACTIVATE_ATOM.store(false, Ordering::Release);
        set_clipboard_popup_state(true, None);
        apply_no_activate_style(hwnd, false);
        unsafe {
            let _ = force_set_foreground_window(hwnd);
            let _ = SetFocus(Some(hwnd));
            let _ = SetTimer(Some(hwnd), TIMER_CARET, 280, None);
        }
    }
    CLIP_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            st.search_focused = true;
            st.search.set_focus(true);
        }
    });
}

fn apply_no_activate_style(hwnd: HWND, no_activate: bool) {
    unsafe {
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as usize;
        let next = if no_activate {
            cur | (WS_EX_NOACTIVATE.0 as usize)
        } else {
            cur & !(WS_EX_NOACTIVATE.0 as usize)
        };
        if next != cur {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next as isize);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

fn poll_clipboard_tick() {
    let seq = current_clipboard_sequence();
    let task = CLIP_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        if !st.settings.paste_enable_monitoring || st.image_extracting {
            return None;
        }
        if seq == 0 || seq == st.last_handled_seq {
            return None;
        }
        // 内部回填窗口内仅跳过，绝不推进 last_handled_seq，防止误吞期间的新外部复制
        if st.paste_guard.is_internal_pasting() {
            return None;
        }
        if st.paste_guard.is_seq_exempt(seq) {
            st.last_handled_seq = seq;
            return None;
        }

        match try_read_non_blocking() {
            ClipboardReadStatus::Busy => None,
            ClipboardReadStatus::Other => {
                st.last_handled_seq = seq;
                st.paste_guard.reset_last_captured();
                None
            }
            ClipboardReadStatus::Text(txt) => {
                st.last_handled_seq = seq;
                if txt.trim().is_empty() || st.paste_guard.should_ignore_captured_text(&txt) {
                    return None;
                }
                let item = ClipboardItem::new_text(txt, now_iso8601_local());
                ingest_clipboard_item(st, item);
                Some((None, st.is_visible))
            }
            ClipboardReadStatus::Image => {
                st.last_handled_seq = seq;
                st.image_extracting = true;
                Some((
                    Some((
                        st.hwnd.0 as isize,
                        seq,
                        st.paths.clone(),
                        Arc::clone(&st.paste_guard),
                    )),
                    false,
                ))
            }
        }
    });

    if let Some((img_job, need_draw)) = task {
        if let Some((hwnd_raw, seq_at_capture, paths, guard)) = img_job {
            thread::spawn(move || {
                struct ExtractDoneGuard {
                    hwnd_raw: isize,
                    com_inited: bool,
                }
                impl Drop for ExtractDoneGuard {
                    fn drop(&mut self) {
                        if self.com_inited {
                            unsafe {
                                CoUninitialize();
                            }
                        }
                        unsafe {
                            let _ = PostMessageW(
                                Some(HWND(self.hwnd_raw as *mut c_void)),
                                WM_APP_NEW_CLIP_ITEM,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                }
                let com_inited = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
                let _done_guard = ExtractDoneGuard {
                    hwnd_raw,
                    com_inited,
                };

                enum ImageCaptureOutcome {
                    Captured(Box<ClipboardItem>),
                    Exempted,
                    Failed,
                }

                let outcome = if let Some((bgra, w, h)) = try_read_image_bgra_from_clipboard()
                    && let Ok(Some(item)) = process_and_save_bgra_image(&paths, &bgra, w, h)
                {
                    let hash = item.image_hash.as_deref().unwrap_or("");
                    if !guard.should_ignore_captured_image_hash(hash) {
                        ImageCaptureOutcome::Captured(Box::new(item))
                    } else {
                        safe_delete_item_files(&paths, &item);
                        ImageCaptureOutcome::Exempted
                    }
                } else {
                    ImageCaptureOutcome::Failed
                };

                let mut produced: Option<ClipboardItem> = match outcome {
                    ImageCaptureOutcome::Captured(item) => Some(*item),
                    ImageCaptureOutcome::Exempted => None,
                    ImageCaptureOutcome::Failed => {
                        if current_clipboard_sequence() == seq_at_capture
                            && let Some(fallback_txt) = try_read_text_only_non_blocking()
                            && !fallback_txt.trim().is_empty()
                            && !guard.should_ignore_captured_text(&fallback_txt)
                        {
                            Some(ClipboardItem::new_text(fallback_txt, now_iso8601_local()))
                        } else {
                            None
                        }
                    }
                };

                if let Some(item) = produced.take()
                    && let Ok(mut q) = PENDING_NEW_ITEMS.lock()
                {
                    q.push(item);
                }
            });
        } else if need_draw {
            render_clipboard();
        }
    }
}

fn ingest_clipboard_item(st: &mut ClipboardState, item: ClipboardItem) {
    if st.storage.has_read_fault() {
        return;
    }
    let is_img = item.is_image();
    let removed = add_clipboard_item(
        &mut st.items,
        item,
        st.settings.paste_enable_text_deduplication,
        st.settings.paste_max_items,
    );
    rebuild_filtered_indices(st);
    let mut removed_images = Vec::new();
    for old in removed {
        if old.is_image() {
            st.thumb_cache.remove(&old.id);
            removed_images.push(old);
        }
    }
    st.storage.queue_save(st.items.clone(), CLIP_DEBOUNCE_MS);
    schedule_image_files_delete_after_flush(
        Arc::clone(&st.storage),
        st.paths.clone(),
        removed_images,
        CLIP_DEBOUNCE_MS + 30,
    );
    if is_img {
        trigger_background_image_cleanup();
    }
}

fn search_frame_rect(w_dip: f32, m: ContentTypography) -> RectF {
    RectF::new(
        (w_dip - m.search_w) * 0.5,
        ((m.title_bar_h - m.search_h) * 0.5).round(),
        m.search_w,
        m.search_h,
    )
}

fn search_inner_rect_px(w_dip: f32, scale: f32, m: ContentTypography) -> RECT {
    let f = search_frame_rect(w_dip, m);
    let mut rc = compute_single_line_centered_rect_px(
        f.x,
        f.y,
        f.w,
        f.h,
        m.search_font,
        SEARCH_PAD_RIGHT,
        scale,
    );
    let left_px = ((f.x + SEARCH_PAD_LEFT) * scale).round() as i32;
    rc.left = left_px.min(rc.right - 10);
    rc
}

fn top_btn_rects(w_dip: f32, title_h: f32) -> [RectF; 2] {
    let y = ((title_h - 26.0) * 0.5).round();
    let right_end = w_dip - H_PAD + 4.0;
    [
        RectF::new(right_end - 54.0, y, 26.0, 26.0),
        RectF::new(right_end - 26.0, y, 26.0, 26.0),
    ]
}

fn list_viewport(st: &ClipboardState) -> RectF {
    let title_h = st.gpu.content_metrics().title_bar_h;
    RectF::new(
        0.0,
        title_h,
        st.width_dip,
        (st.height_dip - title_h - BOTTOM_GRIP_H).max(40.0),
    )
}

fn item_row_height(item: &ClipboardItem, text_row_h: f32) -> f32 {
    if item.is_image() { 66.0 } else { text_row_h }
}

fn rebuild_filtered_indices(st: &mut ClipboardState) {
    st.filtered_indices.clear();
    if st.search_keyword.trim().is_empty() {
        st.filtered_indices.extend(0..st.items.len());
    } else {
        st.filtered_indices.extend(
            filter_clipboard_items(&st.items, &st.search_keyword)
                .into_iter()
                .map(|(orig_i, _)| orig_i),
        );
    }
}

struct SplitMetrics {
    pinned_count: usize,
    pinned_h: f32,
    unpinned_vp: RectF,
    unpinned_total_h: f32,
}

fn compute_split_metrics(
    vp: RectF,
    items: &[ClipboardItem],
    filtered_indices: &[usize],
    text_row_h: f32,
) -> SplitMetrics {
    let mut pinned_count = 0usize;
    let mut pinned_h = 0.0f32;
    let mut unpinned_total_h = 0.0f32;
    for &orig_i in filtered_indices {
        let it = &items[orig_i];
        let rh = item_row_height(it, text_row_h);
        if it.is_pinned {
            pinned_count += 1;
            pinned_h += rh;
        } else {
            unpinned_total_h += rh;
        }
    }
    let min_unpinned = MIN_UNPINNED_VP_H.max(text_row_h);
    let max_pinned_h = (vp.h - min_unpinned).max(0.0);
    let pinned_clamped_h = pinned_h.min(max_pinned_h);
    let unpinned_vp = RectF::new(
        vp.x,
        vp.y + pinned_clamped_h,
        vp.w,
        (vp.h - pinned_clamped_h).max(0.0),
    );
    SplitMetrics {
        pinned_count,
        pinned_h: pinned_clamped_h,
        unpinned_vp,
        unpinned_total_h,
    }
}

fn clamp_scroll(st: &mut ClipboardState) {
    let vp = list_viewport(st);
    let text_row_h = st.gpu.content_metrics().clip_text_row_h;
    let split = compute_split_metrics(vp, &st.items, &st.filtered_indices, text_row_h);
    let max_s = (split.unpinned_total_h - split.unpinned_vp.h).max(0.0);
    st.scroll_offset = st.scroll_offset.clamp(0.0, max_s);
}

fn ensure_selected_visible(st: &mut ClipboardState) {
    let vp = list_viewport(st);
    if st.filtered_indices.is_empty() {
        st.scroll_offset = 0.0;
        return;
    }
    let text_row_h = st.gpu.content_metrics().clip_text_row_h;
    let split = compute_split_metrics(vp, &st.items, &st.filtered_indices, text_row_h);
    let idx = st.selected_visible_idx.min(st.filtered_indices.len() - 1);
    if idx < split.pinned_count {
        clamp_scroll(st);
        return;
    }
    let mut top = 0.0f32;
    let mut row_h = text_row_h;
    for (i, &orig_i) in st.filtered_indices.iter().enumerate().skip(split.pinned_count) {
        let h = item_row_height(&st.items[orig_i], text_row_h);
        if i == idx {
            row_h = h;
            break;
        }
        top += h;
    }
    if top < st.scroll_offset {
        st.scroll_offset = top;
    } else if top + row_h > st.scroll_offset + split.unpinned_vp.h {
        st.scroll_offset = (top + row_h - split.unpinned_vp.h).max(0.0);
    }
    clamp_scroll(st);
}

fn hit_test_row_buttons(w_dip: f32, y: f32, rh: f32, mx: f32, my: f32) -> Option<RowBtn> {
    let del_rc = RectF::new(w_dip - H_PAD - 22.0, y + (rh - 22.0) * 0.5, 22.0, 22.0);
    let pin_rc = RectF::new(del_rc.x - 24.0, del_rc.y, 22.0, 22.0);
    if pin_rc.contains(mx, my) {
        Some(RowBtn::Pin)
    } else if del_rc.contains(mx, my) {
        Some(RowBtn::Delete)
    } else {
        None
    }
}

fn hit_test_clip_row(st: &ClipboardState, mx: f32, my: f32) -> (Option<usize>, Option<RowBtn>) {
    let vp = list_viewport(st);
    if !vp.contains(mx, my) {
        return (None, None);
    }
    let text_row_h = st.gpu.content_metrics().clip_text_row_h;
    let split = compute_split_metrics(vp, &st.items, &st.filtered_indices, text_row_h);

    if split.pinned_count > 0 && my < vp.y + split.pinned_h {
        let mut y = vp.y;
        for (vis_i, &orig_i) in st.filtered_indices.iter().take(split.pinned_count).enumerate() {
            let rh = item_row_height(&st.items[orig_i], text_row_h);
            if my >= y && my < y + rh {
                return (Some(vis_i), hit_test_row_buttons(st.width_dip, y, rh, mx, my));
            }
            y += rh;
        }
        return (None, None);
    }

    if !split.unpinned_vp.contains(mx, my) {
        return (None, None);
    }
    let mut y = split.unpinned_vp.y - st.scroll_offset;
    for (vis_i, &orig_i) in st.filtered_indices.iter().enumerate().skip(split.pinned_count) {
        let rh = item_row_height(&st.items[orig_i], text_row_h);
        if my >= y && my < y + rh {
            return (Some(vis_i), hit_test_row_buttons(st.width_dip, y, rh, mx, my));
        }
        y += rh;
    }
    (None, None)
}

fn sync_hover_from_cursor(st: &mut ClipboardState) {
    if let Some((mx, my)) = cursor_client_dip(st.hwnd, st.dpi) {
        let (row, btn) = hit_test_clip_row(st, mx, my);
        st.hovered_visible_idx = row;
        st.hovered_row_btn = btn;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_clip_row(
    ctx: &ID2D1DeviceContext,
    gpu: &SharedGpu,
    p: &ThemePalette,
    thumb_cache: &HashMap<String, ID2D1Bitmap1>,
    w: f32,
    y: f32,
    rh: f32,
    item: &ClipboardItem,
    is_hov: bool,
    is_sel: bool,
    search_focused: bool,
    hovered_row_btn: Option<RowBtn>,
    pressed_row_btn: Option<RowBtn>,
    draw_bottom_sep: bool,
) {
    let row_rc = RectF::new(H_PAD - 6.0, y + 1.0, w - (H_PAD - 6.0) * 2.0, rh - 2.0);
    if is_hov || is_sel {
        draw_row_highlight(
            ctx,
            row_rc,
            is_sel && (!is_hov || !search_focused),
            p,
        );
    }
    if is_sel {
        draw_selection_pill(ctx, row_rc, p);
    }

    let show_actions = is_hov || pressed_row_btn.is_some();
    let right_reserve = if !show_actions && item.is_pinned { 20.0 } else { 0.0 };
    let content_x = H_PAD + 2.0;
    let content_w = (w - H_PAD - content_x - right_reserve).max(40.0);

    if item.is_image() {
        if let Some(bmp) = thumb_cache.get(&item.id) {
            let sz = unsafe { bmp.GetSize() };
            let draw_h = 54.0f32;
            let draw_w = ((sz.width / sz.height.max(1.0)) * draw_h)
                .clamp(16.0, 140.0)
                .min(content_w);
            let dst = RectF::new(content_x, y + 6.0, draw_w, draw_h);
            draw_rounded_bitmap(ctx, bmp, dst, 4.5, p);
            let meta_x = content_x + draw_w + 8.0;
            let meta_w = (w - H_PAD - right_reserve - meta_x).max(0.0);
            if meta_w > 30.0 {
                let fmt_meta = gpu.fmt_meta();
                draw_text(
                    ctx,
                    &item.display_text(),
                    &fmt_meta,
                    RectF::new(meta_x, y + 6.0, meta_w, draw_h),
                    p.text_secondary,
                );
            }
        } else {
            let fmt_clip = gpu.fmt_clip_wrap();
            draw_text(
                ctx,
                &item.display_text(),
                &fmt_clip,
                RectF::new(content_x, y + 6.0, content_w, rh - 12.0),
                p.text_primary,
            );
        }
    } else {
        let preview = item.display_text();
        let fmt_clip = gpu.fmt_clip_wrap();
        draw_text(
            ctx,
            &preview,
            &fmt_clip,
            RectF::new(content_x, y + 5.0, content_w, rh - 10.0),
            p.text_primary,
        );
    }

    if show_actions {
        let del_rc = RectF::new(w - H_PAD - 22.0, y + (rh - 22.0) * 0.5, 22.0, 22.0);
        let pin_rc = RectF::new(del_rc.x - 24.0, del_rc.y, 22.0, 22.0);
        let pin_hov = is_hov && hovered_row_btn == Some(RowBtn::Pin);
        let del_hov = is_hov && hovered_row_btn == Some(RowBtn::Delete);
        let pin_prs = pressed_row_btn == Some(RowBtn::Pin) && pin_hov;
        let del_prs = pressed_row_btn == Some(RowBtn::Delete) && del_hov;
        draw_icon_btn_bg(ctx, pin_rc, pin_hov, pin_prs, false, p);
        draw_icon_pin(
            ctx,
            &gpu.round_stroke,
            pin_rc.cx(),
            pin_rc.cy() + if pin_prs { 0.5 } else { 0.0 },
            item.is_pinned,
            if item.is_pinned || pin_hov {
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
    } else if item.is_pinned {
        let badge_cx = w - H_PAD - 8.0;
        let badge_cy = y + rh * 0.5;
        let muted_pin = D2D1_COLOR_F {
            a: 0.58,
            ..p.accent_text
        };
        draw_icon_pin(ctx, &gpu.round_stroke, badge_cx, badge_cy, true, muted_pin);
    }

    if draw_bottom_sep {
        draw_hairline_separator(ctx, y + rh - 0.5, w, p);
    }
}

fn render_clipboard() {
    CLIP_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return;
        };
        let Some(st) = guard.as_mut() else {
            return;
        };
        if !st.is_visible {
            return;
        }
        let cur_epoch = st.gpu.device_epoch();
        if st.thumb_cache_epoch != cur_epoch {
            st.thumb_cache.clear();
            st.thumb_cache_epoch = cur_epoch;
        }

        let vp = list_viewport(st);
        let text_row_h = st.gpu.content_metrics().clip_text_row_h;
        let (split, thumb_reqs): (SplitMetrics, Vec<(String, PathBuf)>) = {
            let split = compute_split_metrics(vp, &st.items, &st.filtered_indices, text_row_h);
            let mut reqs: Vec<(String, PathBuf)> = Vec::new();
            let mut pin_y = vp.y;
            for &orig_i in st.filtered_indices.iter().take(split.pinned_count) {
                let it = &st.items[orig_i];
                let rh = item_row_height(it, text_row_h);
                if pin_y < vp.y + split.pinned_h
                    && let Some(tp) = it.thumbnail_path.as_deref()
                    && !st.thumb_cache.contains_key(&it.id)
                    && !st.thumb_failed.contains(&it.id)
                    && let Some(resolved) = st.paths.resolve_clipboard_thumb_path(tp)
                {
                    reqs.push((it.id.clone(), resolved));
                }
                pin_y += rh;
            }

            let mut scan_y = split.unpinned_vp.y - st.scroll_offset;
            for &orig_i in st.filtered_indices.iter().skip(split.pinned_count) {
                let it = &st.items[orig_i];
                let rh = item_row_height(it, text_row_h);
                if scan_y + rh >= split.unpinned_vp.y
                    && scan_y <= split.unpinned_vp.bottom()
                    && let Some(tp) = it.thumbnail_path.as_deref()
                    && !st.thumb_cache.contains_key(&it.id)
                    && !st.thumb_failed.contains(&it.id)
                    && let Some(resolved) = st.paths.resolve_clipboard_thumb_path(tp)
                {
                    reqs.push((it.id.clone(), resolved));
                }
                scan_y += rh;
            }
            (split, reqs)
        };
        if !thumb_reqs.is_empty() {
            let d2d_ctx = st.gpu.d2d_ctx();
            for (id, bmp) in load_png_batch_as_d2d_bitmaps(&d2d_ctx, &thumb_reqs) {
                st.thumb_cache.insert(id, bmp);
            }
            for (id, _) in &thumb_reqs {
                if !st.thumb_cache.contains_key(id) {
                    st.thumb_failed.insert(id.clone());
                }
            }
        }

        let m = st.gpu.content_metrics();
        let w = st.width_dip;
        let h = st.height_dip;
        let search_rc = search_frame_rect(w, m);
        let top_btns = top_btn_rects(w, m.title_bar_h);

        let Some(surf) = st.surface.as_mut() else {
            return;
        };
        let gpu = &st.gpu;
        let p = &st.palette;
        let items = &st.items;
        let visible_indices = &st.filtered_indices;
        let thumb_cache = &st.thumb_cache;

        let _ = surf.render(gpu, |ctx| {
            draw_window_shell(ctx, w, h, p, st.is_pinned_window);

            let fmt_title = gpu.fmt_title();
            let title_w = (search_rc.x - H_PAD - 4.0).max(48.0);
            draw_text(
                ctx,
                "剪贴板",
                &fmt_title,
                RectF::new(H_PAD, 0.0, title_w, m.title_bar_h),
                p.text_primary,
            );

            let is_search_focused = st.search_focused && st.search.is_focused();
            draw_input_frame(ctx, search_rc, is_search_focused, false, p);
            draw_icon_search(
                ctx,
                &gpu.round_stroke,
                search_rc.x + 11.5,
                search_rc.cy(),
                if is_search_focused {
                    p.accent_text
                } else {
                    p.text_secondary
                },
            );
            if st.search_keyword.is_empty() && !st.search.is_ime_composing() {
                let fmt_search = gpu.fmt_search();
                draw_text(
                    ctx,
                    "搜索...",
                    &fmt_search,
                    RectF::new(
                        search_rc.x + SEARCH_PAD_LEFT,
                        search_rc.y,
                        (search_rc.w - SEARCH_PAD_LEFT - SEARCH_PAD_RIGHT).max(12.0),
                        search_rc.h,
                    ),
                    p.text_placeholder,
                );
            }
            let caret_col = if p.is_dark { p.accent_text } else { p.brand };
            st.search.draw_d2d(ctx, caret_col);

            if st.hovered_titlebar || matches!(st.pressed, Some(ClipPressed::Top(_))) {
                let top_kinds = [TopBtn::PinWindow, TopBtn::Close];
                for (&kind, &rc) in top_kinds.iter().zip(top_btns.iter()) {
                    let hov = st.hovered_top_btn == Some(kind);
                    let prs = st.pressed == Some(ClipPressed::Top(kind)) && hov;
                    let is_close = kind == TopBtn::Close;
                    let cy = rc.cy() + if prs { 0.5 } else { 0.0 };
                    draw_icon_btn_bg(ctx, rc, hov, prs, is_close, p);
                    let col = if is_close && hov {
                        p.text_on_danger
                    } else if kind == TopBtn::PinWindow && st.is_pinned_window {
                        p.accent_text
                    } else if hov {
                        p.text_primary
                    } else {
                        p.text_secondary
                    };
                    match kind {
                        TopBtn::PinWindow => draw_icon_pin(
                            ctx,
                            &gpu.round_stroke,
                            rc.cx(),
                            cy,
                            st.is_pinned_window,
                            col,
                        ),
                        TopBtn::Close => {
                            draw_icon_close(ctx, &gpu.round_stroke, rc.cx(), cy, 4.2, col)
                        }
                    }
                }
            }

            if visible_indices.is_empty() {
                unsafe {
                    ctx.PushAxisAlignedClip(&vp.to_d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                }
                let (empty_title, empty_hint) = if st.search_keyword.is_empty() {
                    ("暂无剪贴板记录", "复制的文本与图片将自动收录于此")
                } else {
                    ("无匹配文本记录", "按 Esc 可清空搜索关键词")
                };
                draw_empty_state(
                    ctx,
                    gpu,
                    vp,
                    EmptyGlyph::Clipboard,
                    empty_title,
                    Some(empty_hint),
                    p,
                );
                unsafe {
                    ctx.PopAxisAlignedClip();
                }
            } else {
                if split.pinned_count > 0 && split.pinned_h > 0.0 {
                    let pinned_clip = RectF::new(vp.x, vp.y, vp.w, split.pinned_h);
                    unsafe {
                        ctx.PushAxisAlignedClip(&pinned_clip.to_d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    }
                    let mut y = vp.y;
                    for (vis_i, &orig_i) in visible_indices.iter().take(split.pinned_count).enumerate() {
                        let item = &items[orig_i];
                        let rh = item_row_height(item, text_row_h);
                        if y < pinned_clip.bottom() {
                            let is_last_pinned = vis_i + 1 == split.pinned_count;
                            let prs_btn = match st.pressed.as_ref() {
                                Some(ClipPressed::RowAction(pid, btn)) if pid == &item.id => {
                                    Some(*btn)
                                }
                                _ => None,
                            };
                            draw_clip_row(
                                ctx,
                                gpu,
                                p,
                                thumb_cache,
                                w,
                                y,
                                rh,
                                item,
                                st.hovered_visible_idx == Some(vis_i),
                                st.selected_visible_idx == vis_i,
                                st.search_focused,
                                st.hovered_row_btn,
                                prs_btn,
                                !is_last_pinned && vis_i + 1 < visible_indices.len(),
                            );
                        }
                        y += rh;
                    }
                    unsafe {
                        ctx.PopAxisAlignedClip();
                    }
                    if split.pinned_count < visible_indices.len() {
                        draw_hairline_separator(ctx, vp.y + split.pinned_h - 0.5, w, p);
                    }
                }

                if split.unpinned_vp.h > 0.0 && split.pinned_count < visible_indices.len() {
                    unsafe {
                        ctx.PushAxisAlignedClip(
                            &split.unpinned_vp.to_d2d(),
                            D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        );
                    }
                    let mut y = split.unpinned_vp.y - st.scroll_offset;
                    for (vis_i, &orig_i) in visible_indices.iter().enumerate().skip(split.pinned_count) {
                        let item = &items[orig_i];
                        let rh = item_row_height(item, text_row_h);
                        if y + rh >= split.unpinned_vp.y && y <= split.unpinned_vp.bottom() {
                            let prs_btn = match st.pressed.as_ref() {
                                Some(ClipPressed::RowAction(pid, btn)) if pid == &item.id => {
                                    Some(*btn)
                                }
                                _ => None,
                            };
                            draw_clip_row(
                                ctx,
                                gpu,
                                p,
                                thumb_cache,
                                w,
                                y,
                                rh,
                                item,
                                st.hovered_visible_idx == Some(vis_i),
                                st.selected_visible_idx == vis_i,
                                st.search_focused,
                                st.hovered_row_btn,
                                prs_btn,
                                vis_i + 1 < visible_indices.len(),
                            );
                        }
                        y += rh;
                    }
                    unsafe {
                        ctx.PopAxisAlignedClip();
                    }
                }
            }

            draw_thin_scrollbar(
                ctx,
                RectF::new(w - 8.0, split.unpinned_vp.y, 7.0, split.unpinned_vp.h),
                st.scroll_offset,
                split.unpinned_total_h,
                0.78,
                p,
            );

            draw_resize_grip(ctx, gpu, w, h, p);
        });
    });
}

fn sync_search_text_after_input() {
    CLIP_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            if st.search.is_ime_composing() {
                return;
            }
            let raw = st.search.get_text();
            let safe = limit_search_text(&raw);
            if safe != raw {
                st.search.set_text(&safe, false);
                let len = safe.encode_utf16().count() as i32;
                st.search.set_selection(len, len);
            }
            if st.search_keyword != safe {
                st.search_keyword = safe;
                rebuild_filtered_indices(st);
                st.selected_visible_idx = 0;
                st.scroll_offset = 0.0;
            }
        }
    });
}

fn ensure_class_registered() {
    CLIP_REG.call_once(|| {
        register_window_class(CLIP_CLASS, Some(clip_wnd_proc), true);
    });
}

unsafe extern "system" fn clip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => {
            if CLIP_NO_ACTIVATE_ATOM.load(Ordering::Acquire) {
                return LRESULT(MA_NOACTIVATE as isize);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == WA_INACTIVE as usize {
                if is_deactivated_to_external(lparam) {
                    let should_hide = CLIP_STATE.with(|cell| {
                        cell.try_borrow()
                            .ok()
                            .and_then(|g| {
                                g.as_ref().map(|st| {
                                    st.is_visible && !st.is_pinned_window && !st.no_activate_mode
                                })
                            })
                            .unwrap_or(false)
                    });
                    if should_hide {
                        hide_clipboard_window();
                    }
                }
            } else if lparam.0 != 0 {
                let prev = HWND(lparam.0 as *mut c_void);
                if is_external_process_window(prev) {
                    CLIP_STATE.with(|cell| {
                        if let Ok(mut guard) = cell.try_borrow_mut()
                            && let Some(st) = guard.as_mut()
                        {
                            st.last_target_hwnd = prev;
                        }
                    });
                }
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            let need_timer = CLIP_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                if st.is_visible && !st.no_activate_mode && st.search_focused {
                    st.search.set_focus(true);
                    return true;
                }
                false
            });
            if need_timer {
                unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_CARET, 280, None);
                }
                render_clipboard();
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_CARET);
            }
            let need_draw = CLIP_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                st.search.set_focus(false);
                st.is_visible
            });
            if need_draw {
                render_clipboard();
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            hide_clipboard_window();
            LRESULT(0)
        }
        WM_PAINT => paint_window(hwnd, render_clipboard),
        WM_APP_HIDE_AFTER_PASTE => {
            hide_clipboard_window();
            LRESULT(0)
        }
        WM_TIMER => {
            let tid = wparam.0;
            if tid == TIMER_POLL_CLIPBOARD {
                poll_clipboard_tick();
                return LRESULT(0);
            }
            if tid == TIMER_CLEANUP_INIT {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_CLEANUP_INIT);
                }
                trigger_background_image_cleanup();
                return LRESULT(0);
            }
            if tid == TIMER_CLEANUP_PERIODIC {
                trigger_background_image_cleanup();
                return LRESULT(0);
            }
            if tid == TIMER_CARET {
                render_clipboard();
                return LRESULT(0);
            }
            let handled = CLIP_STATE.with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .and_then(|mut g| g.as_mut().map(|st| st.search.handle_timer(tid)))
                    .unwrap_or(false)
            });
            if handled {
                render_clipboard();
            }
            LRESULT(0)
        }
        WM_APP_NEW_CLIP_ITEM => {
            // 先借用 CLIP_STATE 再排空队列；借用忙时重投递，防止丢图或遗漏复位 image_extracting
            let res: Option<bool> = CLIP_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return None;
                };
                let Some(st) = guard.as_mut() else {
                    return Some(false);
                };
                let new_items: Vec<ClipboardItem> = PENDING_NEW_ITEMS
                    .lock()
                    .map(|mut q| q.drain(..).collect())
                    .unwrap_or_default();
                st.image_extracting = false;
                for it in new_items {
                    ingest_clipboard_item(st, it);
                }
                Some(st.is_visible)
            });
            match res {
                Some(true) => render_clipboard(),
                Some(false) => {}
                None => unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_NEW_CLIP_ITEM, WPARAM(0), LPARAM(0));
                },
            }
            LRESULT(0)
        }
        WM_APP_CLEANUP_REMOVE_IDS => {
            enum CleanupOutcome {
                RetryLater,
                NoChange,
                Removed {
                    storage: Arc<DebouncedJsonLinesStorage<ClipboardItem>>,
                    paths: AppPaths,
                    removed_images: Vec<ClipboardItem>,
                    need_draw: bool,
                },
            }
            let outcome = CLIP_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return CleanupOutcome::RetryLater;
                };
                let Some(st) = guard.as_mut() else {
                    return CleanupOutcome::NoChange;
                };
                let ids: HashSet<String> = PENDING_CLEANUP_IDS
                    .lock()
                    .map(|mut q| q.drain(..).collect())
                    .unwrap_or_default();
                if ids.is_empty() || st.storage.has_read_fault() {
                    return CleanupOutcome::NoChange;
                }
                let prev_len = st.items.len();
                let mut removed_images = Vec::new();
                let mut next_items = Vec::with_capacity(prev_len);
                for it in st.items.drain(..) {
                    if ids.contains(&it.id) {
                        st.thumb_cache.remove(&it.id);
                        st.thumb_failed.remove(&it.id);
                        if it.is_image() {
                            removed_images.push(it);
                        }
                    } else {
                        next_items.push(it);
                    }
                }
                let changed = next_items.len() != prev_len;
                st.items = next_items;
                if changed {
                    rebuild_filtered_indices(st);
                    st.storage.queue_save(st.items.clone(), CLIP_DEBOUNCE_MS);
                    clamp_scroll(st);
                    let vis_len = st.filtered_indices.len();
                    st.selected_visible_idx = if vis_len == 0 {
                        0
                    } else {
                        st.selected_visible_idx.min(vis_len - 1)
                    };
                    return CleanupOutcome::Removed {
                        storage: Arc::clone(&st.storage),
                        paths: st.paths.clone(),
                        removed_images,
                        need_draw: st.is_visible,
                    };
                }
                CleanupOutcome::NoChange
            });
            match outcome {
                CleanupOutcome::RetryLater => unsafe {
                    let _ =
                        PostMessageW(Some(hwnd), WM_APP_CLEANUP_REMOVE_IDS, WPARAM(0), LPARAM(0));
                },
                CleanupOutcome::Removed {
                    storage,
                    paths,
                    removed_images,
                    need_draw,
                } => {
                    schedule_image_files_delete_after_flush(
                        storage,
                        paths,
                        removed_images,
                        CLIP_DEBOUNCE_MS + 30,
                    );
                    if need_draw {
                        render_clipboard();
                    }
                }
                CleanupOutcome::NoChange => {}
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_TAB.0 {
                let now_search_focused = CLIP_STATE.with(|cell| {
                    let Ok(mut guard) = cell.try_borrow_mut() else {
                        return None;
                    };
                    let st = guard.as_mut()?;
                    if st.search_focused {
                        st.search_focused = false;
                        st.search.set_focus(false);
                        let vis_len = st.filtered_indices.len();
                        if vis_len > 0 && st.selected_visible_idx >= vis_len {
                            st.selected_visible_idx = 0;
                        }
                        ensure_selected_visible(st);
                        Some(false)
                    } else {
                        st.search_focused = true;
                        st.search.set_focus(true);
                        Some(true)
                    }
                });
                if let Some(focused) = now_search_focused {
                    unsafe {
                        if focused {
                            let _ = SetTimer(Some(hwnd), TIMER_CARET, 280, None);
                        } else {
                            let _ = KillTimer(Some(hwnd), TIMER_CARET);
                        }
                    }
                    render_clipboard();
                }
                return LRESULT(0);
            }

            let is_composing = CLIP_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|st| st.search_focused && st.search.is_ime_composing()))
                    .unwrap_or(false)
            });
            if !is_composing && (vk == VK_UP.0 || vk == VK_DOWN.0 || vk == VK_RETURN.0) {
                handle_clipboard_no_activate_nav(u32::from(vk));
                return LRESULT(0);
            }
            let forwarded = CLIP_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                    && st.search_focused
                {
                    let _ = st.search.handle_window_message(msg, wparam, lparam);
                    return true;
                }
                false
            });
            if forwarded {
                sync_search_text_after_input();
                render_clipboard();
            }
            LRESULT(0)
        }
        WM_CHAR | WM_KEYUP | WM_DEADCHAR | WM_UNICHAR => {
            if msg == WM_CHAR && (wparam.0 == '\r' as usize || wparam.0 == '\t' as usize) {
                return LRESULT(0);
            }
            let forwarded = CLIP_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                    && st.search_focused
                {
                    let _ = st.search.handle_window_message(msg, wparam, lparam);
                    return true;
                }
                false
            });
            if forwarded {
                sync_search_text_after_input();
                render_clipboard();
            }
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
            let res = CLIP_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = guard.as_mut()?;
                st.search.handle_window_message(msg, wparam, lparam)
            });
            if matches!(msg, WM_IME_ENDCOMPOSITION | WM_IME_CHAR) {
                sync_search_text_after_input();
            }
            render_clipboard();
            finish_ime_message(hwnd, msg, wparam, lparam, res)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as u16 as i16) as f32;
            CLIP_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    st.scroll_offset -= delta * 0.35;
                    clamp_scroll(st);
                    sync_hover_from_cursor(st);
                }
            });
            render_clipboard();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            track_mouse_leave(hwnd);
            let mut resize_plan: Option<(i32, i32)> = None;
            let mut cursor_resize = false;
            let mut over_search = false;
            let mut need_draw = false;

            CLIP_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return;
                };
                let Some(st) = guard.as_mut() else {
                    return;
                };
                let m = st.gpu.content_metrics();
                let scale = st.dpi as f32 / 96.0;
                if let Some((nw, nh, pw, ph)) =
                    st.resize.compute_clamped(hwnd, st.dpi, m.clip_min_w, MIN_H)
                {
                    st.width_dip = nw;
                    st.height_dip = nh;
                    st.user_resized = true;
                    st.search.set_bounds_and_theme(
                        search_inner_rect_px(nw, scale, m),
                        st.dpi,
                        st.palette.is_dark,
                    );
                    clamp_scroll(st);
                    if let Some(surf) = st.surface.as_mut() {
                        let _ = surf.ensure_sized(&st.gpu, pw as u32, ph as u32, st.dpi, RADIUS_WINDOW);
                    }
                    resize_plan = Some((pw, ph));
                    cursor_resize = true;
                    need_draw = true;
                    return;
                }

                let (mx_px, my_px) = lparam_point_px(lparam);
                over_search = st.pressed.is_none()
                    && (st.search.has_capture() || st.search.update_cursor_at(mx_px, my_px));
                if over_search {
                    let clamped = st.search.clamp_client_lparam(lparam);
                    let _ = st.search.handle_window_message(msg, wparam, clamped);
                }

                let mx = mx_px as f32 / scale;
                let my = my_px as f32 / scale;
                cursor_resize = !over_search
                    && st.pressed.is_none()
                    && RectF::new(st.width_dip - 14.0, st.height_dip - 14.0, 14.0, 14.0)
                        .contains(mx, my);

                let title_h = st.gpu.content_metrics().title_bar_h;
                let new_titlebar =
                    (0.0..=st.width_dip).contains(&mx) && (0.0..=title_h).contains(&my);
                let top_btns = top_btn_rects(st.width_dip, title_h);
                let new_top = if new_titlebar {
                    if top_btns[0].contains(mx, my) {
                        Some(TopBtn::PinWindow)
                    } else if top_btns[1].contains(mx, my) {
                        Some(TopBtn::Close)
                    } else {
                        None
                    }
                } else {
                    None
                };

                let (new_row, new_row_btn) = hit_test_clip_row(st, mx, my);
                let sel_changed = if let Some(vis_i) = new_row {
                    let changed = st.selected_visible_idx != vis_i;
                    st.selected_visible_idx = vis_i;
                    changed
                } else {
                    false
                };

                if sel_changed
                    || new_titlebar != st.hovered_titlebar
                    || new_top != st.hovered_top_btn
                    || new_row != st.hovered_visible_idx
                    || new_row_btn != st.hovered_row_btn
                {
                    st.hovered_titlebar = new_titlebar;
                    st.hovered_top_btn = new_top;
                    st.hovered_visible_idx = new_row;
                    st.hovered_row_btn = new_row_btn;
                    need_draw = true;
                }
            });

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
            if cursor_resize {
                unsafe {
                    let cur = LoadCursorW(None, IDC_SIZENWSE).unwrap_or_default();
                    SetCursor(Some(cur));
                }
            } else if !over_search {
                unsafe {
                    let cur = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
                    SetCursor(Some(cur));
                }
            }
            if need_draw {
                render_clipboard();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            CLIP_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    st.hovered_titlebar = false;
                    st.hovered_visible_idx = None;
                    st.hovered_row_btn = None;
                    st.hovered_top_btn = None;
                }
            });
            render_clipboard();
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            enum ClickAct {
                None,
                FocusSearch,
                CapturePressed,
                DragWin,
                StartResize,
                Paste(usize),
            }
            let act = CLIP_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return ClickAct::None;
                };
                let Some(st) = guard.as_mut() else {
                    return ClickAct::None;
                };
                let m = st.gpu.content_metrics();
                let (mx, my) = lparam_point_dip(lparam, st.dpi);

                if search_frame_rect(st.width_dip, m).contains(mx, my) {
                    st.search_focused = true;
                    return ClickAct::FocusSearch;
                }

                let top_btns = top_btn_rects(st.width_dip, m.title_bar_h);
                if top_btns[0].contains(mx, my) {
                    st.hovered_titlebar = true;
                    st.hovered_top_btn = Some(TopBtn::PinWindow);
                    st.pressed = Some(ClipPressed::Top(TopBtn::PinWindow));
                    return ClickAct::CapturePressed;
                }
                if top_btns[1].contains(mx, my) {
                    st.hovered_titlebar = true;
                    st.hovered_top_btn = Some(TopBtn::Close);
                    st.pressed = Some(ClipPressed::Top(TopBtn::Close));
                    return ClickAct::CapturePressed;
                }

                if RectF::new(st.width_dip - 14.0, st.height_dip - 14.0, 14.0, 14.0).contains(mx, my) {
                    st.resize.begin(st.width_dip, st.height_dip);
                    return ClickAct::StartResize;
                }

                let (hit_row, hit_btn) = hit_test_clip_row(st, mx, my);
                if let Some(vis_i) = hit_row {
                    if let Some(btn) = hit_btn {
                        let item_id = st
                            .filtered_indices
                            .get(vis_i)
                            .and_then(|&orig_i| st.items.get(orig_i))
                            .map(|it| it.id.clone());
                        if let Some(id) = item_id {
                            st.hovered_visible_idx = Some(vis_i);
                            st.hovered_row_btn = Some(btn);
                            st.pressed = Some(ClipPressed::RowAction(id, btn));
                            return ClickAct::CapturePressed;
                        }
                    }
                    st.selected_visible_idx = vis_i;
                    return ClickAct::Paste(vis_i);
                }

                if my <= m.title_bar_h {
                    return ClickAct::DragWin;
                }
                ClickAct::None
            });

            match act {
                ClickAct::FocusSearch => {
                    promote_out_of_no_activate();
                    unsafe {
                        let _ = SetTimer(Some(hwnd), TIMER_CARET, 280, None);
                    }
                    CLIP_STATE.with(|cell| {
                        if let Ok(mut guard) = cell.try_borrow_mut()
                            && let Some(st) = guard.as_mut()
                        {
                            let clamped = st.search.clamp_client_lparam(lparam);
                            let _ = st.search.handle_window_message(msg, wparam, clamped);
                        }
                    });
                    render_clipboard();
                }
                ClickAct::CapturePressed => {
                    set_window_capture(hwnd);
                    render_clipboard();
                }
                ClickAct::StartResize => set_window_capture(hwnd),
                ClickAct::DragWin => begin_caption_drag_and_clamp(hwnd),
                ClickAct::Paste(vis_i) => paste_visible_item(vis_i, true),
                ClickAct::None => {}
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            enum UpAct {
                None,
                Redraw,
                ToggleWinPin,
                Close,
                FaultReadonly,
                RedrawAndDeleteImage(
                    Arc<DebouncedJsonLinesStorage<ClipboardItem>>,
                    AppPaths,
                    Box<ClipboardItem>,
                ),
            }
            let (release_cap, up_act) = CLIP_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return (false, UpAct::None);
                };
                let Some(st) = guard.as_mut() else {
                    return (false, UpAct::None);
                };
                if let Some(pressed) = st.pressed.take() {
                    let m = st.gpu.content_metrics();
                    let (mx, my) = lparam_point_dip(lparam, st.dpi);
                    let act = match pressed {
                        ClipPressed::Top(kind) => {
                            let top_btns = top_btn_rects(st.width_dip, m.title_bar_h);
                            let idx = usize::from(kind == TopBtn::Close);
                            if top_btns[idx].contains(mx, my) {
                                match kind {
                                    TopBtn::PinWindow => {
                                        st.is_pinned_window = !st.is_pinned_window;
                                        UpAct::ToggleWinPin
                                    }
                                    TopBtn::Close => UpAct::Close,
                                }
                            } else {
                                UpAct::Redraw
                            }
                        }
                        ClipPressed::RowAction(pressed_id, btn) => {
                            let (hr, hb) = hit_test_clip_row(st, mx, my);
                            let matched = if let (Some(vis_i), Some(hit_b)) = (hr, hb)
                                && hit_b == btn
                            {
                                st.filtered_indices
                                    .get(vis_i)
                                    .and_then(|&orig_i| st.items.get(orig_i).map(|it| (orig_i, it)))
                                    .filter(|(_, it)| it.id == pressed_id)
                                    .map(|(orig_i, it)| (orig_i, it.id.clone(), it.content.clone()))
                            } else {
                                None
                            };
                            if let Some((orig_i, id, content_opt)) = matched {
                                match btn {
                                    RowBtn::Pin => {
                                        if st.storage.has_read_fault() {
                                            UpAct::FaultReadonly
                                        } else {
                                            let now = now_iso8601_local();
                                            if toggle_pin_item(&mut st.items, &id, &now).is_ok() {
                                                rebuild_filtered_indices(st);
                                                st.storage
                                                    .queue_save(st.items.clone(), CLIP_DEBOUNCE_MS);
                                                clamp_scroll(st);
                                            }
                                            let (nr, nb) = hit_test_clip_row(st, mx, my);
                                            st.hovered_visible_idx = nr;
                                            st.hovered_row_btn = nb;
                                            UpAct::Redraw
                                        }
                                    }
                                    RowBtn::Delete => {
                                        if st.storage.has_read_fault() {
                                            UpAct::FaultReadonly
                                        } else {
                                            let removed = st.items.remove(orig_i);
                                            rebuild_filtered_indices(st);
                                            let mut del_img = None;
                                            if removed.is_image() {
                                                st.paste_guard
                                                    .clear_last_captured_image_if_matches(
                                                        removed.image_hash.as_deref(),
                                                    );
                                                st.thumb_cache.remove(&removed.id);
                                                st.thumb_failed.remove(&removed.id);
                                                del_img = Some(Box::new(removed));
                                            } else {
                                                st.paste_guard.clear_last_captured_if_matches(
                                                    content_opt.as_deref(),
                                                );
                                            }
                                            st.storage
                                                .queue_save(st.items.clone(), CLIP_DEBOUNCE_MS);
                                            clamp_scroll(st);
                                            let vis_len = st.filtered_indices.len();
                                            if vis_len == 0 {
                                                st.selected_visible_idx = 0;
                                            } else if st.selected_visible_idx >= vis_len {
                                                st.selected_visible_idx = vis_len - 1;
                                            }
                                            let (nr, nb) = hit_test_clip_row(st, mx, my);
                                            st.hovered_visible_idx = nr;
                                            st.hovered_row_btn = nb;
                                            if let Some(img) = del_img {
                                                UpAct::RedrawAndDeleteImage(
                                                    Arc::clone(&st.storage),
                                                    st.paths.clone(),
                                                    img,
                                                )
                                            } else {
                                                UpAct::Redraw
                                            }
                                        }
                                    }
                                }
                            } else {
                                st.hovered_visible_idx = hr;
                                st.hovered_row_btn = hb;
                                UpAct::Redraw
                            }
                        }
                    };
                    return (true, act);
                }

                let r = st.resize.finish();
                if st.search.has_capture() {
                    let clamped = st.search.clamp_client_lparam(lparam);
                    let _ = st.search.handle_window_message(msg, wparam, clamped);
                }
                (r, UpAct::None)
            });
            if release_cap {
                release_window_capture();
            }
            match up_act {
                UpAct::ToggleWinPin => {
                    promote_out_of_no_activate();
                    render_clipboard();
                }
                UpAct::Close => hide_clipboard_window(),
                UpAct::Redraw => render_clipboard(),
                UpAct::RedrawAndDeleteImage(storage, paths, img) => {
                    schedule_image_files_delete_after_flush(
                        storage,
                        paths,
                        vec![*img],
                        CLIP_DEBOUNCE_MS + 30,
                    );
                    render_clipboard();
                }
                UpAct::FaultReadonly => {
                    beep_warning();
                    record_step("Clipboard", "只读保护态拦截剪贴板置顶或删除");
                    render_clipboard();
                    notify_storage_fault("clipboard.jsonl");
                }
                UpAct::None => {}
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_RBUTTONUP => {
            CLIP_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                    && st.search.has_capture()
                {
                    let clamped = st.search.clamp_client_lparam(lparam);
                    let _ = st.search.handle_window_message(msg, wparam, clamped);
                }
            });
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let need_draw = CLIP_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    st.resize.finish();
                    if st.search.has_capture() {
                        let _ = st.search.handle_window_message(msg, wparam, lparam);
                    }
                    return st.pressed.take().is_some();
                }
                false
            });
            if need_draw {
                render_clipboard();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let cur_size = CLIP_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|st| (st.width_dip, st.height_dip)))
            });
            if let Some((w_dip, h_dip)) = cur_size
                && let Some((new_dpi, pw, ph)) =
                    apply_wm_dpichanged(hwnd, wparam, lparam, w_dip, h_dip)
            {
                let s = new_dpi as f32 / 96.0;
                CLIP_STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                    {
                        let m = st.gpu.content_metrics();
                        st.dpi = new_dpi;
                        st.search.set_bounds_and_theme(
                            search_inner_rect_px(st.width_dip, s, m),
                            new_dpi,
                            st.palette.is_dark,
                        );
                        if let Some(surf) = st.surface.as_mut() {
                            let _ = surf.ensure_sized(&st.gpu, pw, ph, new_dpi, RADIUS_WINDOW);
                        }
                    }
                });
                render_clipboard();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            CLIP_HWND_RAW.store(0, Ordering::Relaxed);
            CLIP_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(mut st) = guard.take()
                {
                    let _ = st.storage.flush();
                    st.thumb_cache.clear();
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
