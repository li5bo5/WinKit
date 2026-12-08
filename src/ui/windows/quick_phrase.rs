//! 常用短语浮窗（按需可隐，固定宽 `300 DIP`，自适应高 `<= 380`，插入符跟随，单键 `1`~`9` 直选，无痕借道粘贴）。

use std::cell::RefCell;
use std::ffi::c_void;
use std::fs;
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SetFocus, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_LWIN, VK_RETURN, VK_RWIN,
    VK_SHIFT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetWindowRect, HWND_TOPMOST, SW_HIDE, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos, ShowWindow, WM_APP, WM_CAPTURECHANGED,
    WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_PAINT, WM_SYSCHAR, WM_SYSKEYDOWN, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::domain::clipboard_policy::quick_pick_index;
use crate::domain::model::QuickPhraseItem;
use crate::domain::window_layout::compute_popup_position;
use crate::platform::clipboard_io::{SelfPasteGuard, execute_quick_phrase_seamless_paste};
use crate::platform::hooks::set_quick_phrase_popup_visible;
use crate::platform::theme_sys::ThemePalette;
use crate::platform::win_layer::{
    force_set_foreground_window, get_caret_anchor_or_mouse, monitor_work_area_for_point_px,
    record_step,
};
use crate::storage::jsonl::JsonLinesStorage;
use crate::storage::paths::AppPaths;
use crate::ui::backdrop::apply_window_backdrop;
use crate::ui::gpu::SharedGpu;
use crate::ui::surface::WindowSurface;
use crate::ui::tokens::{EmptyGlyph, H_PAD, RADIUS_CONTROL, RADIUS_WINDOW, draw_icon_edit};
use crate::ui::widgets::{
    RectF, draw_empty_state, draw_hairline_separator, draw_icon_btn_bg, draw_quick_pick_index,
    draw_row_highlight, draw_selection_pill, draw_text, draw_thin_scrollbar, draw_window_shell,
};
use crate::ui::windows::window_shell::{
    apply_wm_dpichanged, paint_window, register_window_class, release_window_capture,
    set_window_capture, track_mouse_leave,
};

const PHRASE_CLASS: PCWSTR = w!("WinKit_QuickPhraseWindow_v3");
const MAX_WIN_H: f32 = 380.0;
const MAX_LIST_H: f32 = 320.0;
const WARN_H: f32 = 24.0;

fn phrase_header_h(gpu: &SharedGpu) -> f32 {
    (gpu.content_metrics().title_bar_h - 4.0).max(34.0)
}

fn phrase_row_h(gpu: &SharedGpu) -> f32 {
    gpu.content_metrics().phrase_row_h
}

fn desired_window_height_dip(
    item_count: usize,
    has_format_error: bool,
    header_h: f32,
    row_h: f32,
) -> f32 {
    let warn_h = if has_format_error { WARN_H } else { 0.0 };
    let list_h = if item_count == 0 {
        96.0
    } else {
        (item_count as f32 * row_h).min(MAX_LIST_H)
    };
    (header_h + warn_h + list_h + 8.0).min(MAX_WIN_H)
}

const WM_APP_HIDE_AFTER_PASTE: u32 = WM_APP + 31;

static PHRASE_HWND_RAW: AtomicIsize = AtomicIsize::new(0);

/// 获取常用短语浮窗句柄。
pub fn quick_phrase_window_hwnd() -> HWND {
    HWND(PHRASE_HWND_RAW.load(Ordering::Relaxed) as *mut c_void)
}

struct QuickPhraseState {
    hwnd: HWND,
    dpi: u32,
    width_dip: f32,
    height_dip: f32,
    palette: ThemePalette,
    paths: AppPaths,
    gpu: Rc<SharedGpu>,
    surface: Option<WindowSurface>,
    storage: JsonLinesStorage<QuickPhraseItem>,
    paste_guard: Arc<SelfPasteGuard>,

    items: Vec<QuickPhraseItem>,
    last_valid_cache: Vec<QuickPhraseItem>,
    has_format_error: bool,

    is_visible: bool,
    last_target_hwnd: HWND,
    selected_idx: usize,
    hovered_idx: Option<usize>,
    hovered_edit_btn: bool,
    pressed_edit_btn: bool,
    scroll_offset: f32,
}

thread_local! {
    static PHRASE_STATE: RefCell<Option<QuickPhraseState>> = const { RefCell::new(None) };
    static PHRASE_REG: RefCell<bool> = const { RefCell::new(false) };
}

/// 初始化按需可隐常用短语浮窗（缺失文件时自动落盘内置 3 条默认短语）。
pub fn init_quick_phrase_window(
    gpu: Rc<SharedGpu>,
    palette: ThemePalette,
    paths: AppPaths,
    paste_guard: Arc<SelfPasteGuard>,
) -> HWND {
    ensure_class_registered();
    let _ = paths.ensure_directories();

    // 常用短语面向用户手工编辑，禁用 ReadFault 熔断并启用黄条 + 内存缓存回退
    let storage = JsonLinesStorage::<QuickPhraseItem>::new(paths.phrases(), false);
    if !paths.phrases().exists() {
        let _ = storage.save(&QuickPhraseItem::default_phrases());
    }

    let init_w = gpu.content_metrics().phrase_win_w;
    let hwnd = unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            PHRASE_CLASS,
            w!("WinKit 常用短语"),
            WS_POPUP,
            -32000,
            -32000,
            init_w as i32,
            150,
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("创建 QuickPhraseWindow 失败")
    };

    let surface = WindowSurface::new(&gpu, hwnd).ok();
    let mut state = QuickPhraseState {
        hwnd,
        dpi: 96,
        width_dip: init_w,
        height_dip: 140.0,
        palette,
        paths,
        gpu,
        surface,
        storage,
        paste_guard,
        items: Vec::new(),
        last_valid_cache: Vec::new(),
        has_format_error: false,
        is_visible: false,
        last_target_hwnd: HWND::default(),
        selected_idx: 0,
        hovered_idx: None,
        hovered_edit_btn: false,
        pressed_edit_btn: false,
        scroll_offset: 0.0,
    };
    reload_phrases(&mut state);

    PHRASE_HWND_RAW.store(hwnd.0 as isize, Ordering::Relaxed);
    PHRASE_STATE.with(|cell| {
        *cell.borrow_mut() = Some(state);
    });
    hwnd
}

/// 热重载 `Data/phrases.jsonl` 并在目标窗口插入符（回退鼠标）防溢出弹出。
pub fn show_quick_phrase_near_caret(target_hwnd: HWND) {
    let (anchor_pt, used_caret) = get_caret_anchor_or_mouse(target_hwnd);
    let (work, scale) = monitor_work_area_for_point_px(anchor_pt);
    let target_dpi = (scale * 96.0).round().max(96.0) as u32;

    let plan = PHRASE_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        reload_phrases(st);
        st.last_target_hwnd = target_hwnd;
        st.dpi = target_dpi;
        st.is_visible = true;
        st.selected_idx = 0;
        st.hovered_idx = None;
        st.hovered_edit_btn = false;
        st.pressed_edit_btn = false;
        st.scroll_offset = 0.0;

        let m = st.gpu.content_metrics();
        let hdr_h = phrase_header_h(&st.gpu);
        st.width_dip = m.phrase_win_w;
        st.height_dip =
            desired_window_height_dip(st.items.len(), st.has_format_error, hdr_h, m.phrase_row_h);

        let pw = (st.width_dip * scale).round() as i32;
        let ph = (st.height_dip * scale).round() as i32;
        let offset_px = if used_caret {
            0
        } else {
            (10.0 * scale).round() as i32
        };
        let (x, y) = compute_popup_position(anchor_pt.x, anchor_pt.y, offset_px, pw, ph, work, scale);

        if let Some(surf) = st.surface.as_mut() {
            let _ = surf.ensure_sized(&st.gpu, pw as u32, ph as u32, target_dpi, RADIUS_WINDOW);
        }
        Some((st.hwnd, x, y, pw, ph, st.palette.is_dark))
    });

    let Some((hwnd, x, y, pw, ph, is_dark)) = plan else {
        return;
    };
    set_quick_phrase_popup_visible(true);
    apply_window_backdrop(hwnd, is_dark);
    render_phrases();
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, pw, ph, SWP_NOACTIVATE);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = force_set_foreground_window(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
}

/// 隐藏短语浮窗（可选归还前台焦点）并立即释放 DXGI 交换链。
pub fn hide_quick_phrase_window(restore_focus: bool) {
    let info = PHRASE_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        if !st.is_visible {
            return None;
        }
        st.is_visible = false;
        st.pressed_edit_btn = false;
        if let Some(surf) = st.surface.as_mut() {
            surf.release_buffers(&st.gpu);
        }
        Some((st.hwnd, st.last_target_hwnd))
    });
    let Some((hwnd, target)) = info else { return };
    set_quick_phrase_popup_visible(false);
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    if restore_focus && !target.0.is_null() {
        let _ = force_set_foreground_window(target);
    }
}

/// 全局鼠标点击外部自动隐藏。
pub fn handle_quick_phrase_global_mouse_down(screen_x: i32, screen_y: i32) {
    let should_hide = PHRASE_STATE.with(|cell| {
        let Ok(guard) = cell.try_borrow() else {
            return false;
        };
        let Some(st) = guard.as_ref() else {
            return false;
        };
        if !st.is_visible {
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
    if should_hide {
        hide_quick_phrase_window(false);
    }
}

/// 更新主题色板与内容字号（若浮窗处于可见态则同步适配新宽高/行高并重绘）。
pub fn update_quick_phrase_theme(palette: ThemePalette) {
    let info = PHRASE_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            st.palette = palette;
            if st.is_visible {
                let m = st.gpu.content_metrics();
                let hdr_h = phrase_header_h(&st.gpu);
                let new_w = m.phrase_win_w;
                let new_h = desired_window_height_dip(
                    st.items.len(),
                    st.has_format_error,
                    hdr_h,
                    m.phrase_row_h,
                );
                let size_changed =
                    (new_w - st.width_dip).abs() >= 0.5 || (new_h - st.height_dip).abs() >= 0.5;
                st.width_dip = new_w;
                st.height_dip = new_h;
                let vp = list_viewport(st);
                let max_s = (st.items.len() as f32 * m.phrase_row_h - vp.h).max(0.0);
                st.scroll_offset = st.scroll_offset.clamp(0.0, max_s);
                let scale = st.dpi as f32 / 96.0;
                let pw = (new_w * scale).round() as u32;
                let ph = (new_h * scale).round() as u32;
                if size_changed && let Some(surf) = st.surface.as_mut() {
                    let _ = surf.ensure_sized(&st.gpu, pw, ph, st.dpi, RADIUS_WINDOW);
                }
                return Some((st.hwnd, true, size_changed, pw as i32, ph as i32));
            }
            return Some((st.hwnd, false, false, 0, 0));
        }
        None
    });
    if let Some((hwnd, visible, size_changed, pw, ph)) = info {
        apply_window_backdrop(hwnd, palette.is_dark);
        if visible {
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
            render_phrases();
        }
    }
}

/// 确保 `Data/phrases.jsonl` 存在（若缺失则自动写入默认短语，供设置页“编辑”按钮调用）。
pub fn ensure_phrases_file_exists(paths: &AppPaths) {
    let _ = paths.ensure_directories();
    if !paths.phrases().exists() {
        let store = JsonLinesStorage::<QuickPhraseItem>::new(paths.phrases(), false);
        let _ = store.save(&QuickPhraseItem::default_phrases());
    }
}

/// 将短语库恢复为内置默认短语并同步刷新内存缓存（供设置页“重置”按钮在借用外委托调用）。
pub fn reset_default_phrases(paths: &AppPaths) {
    let _ = paths.ensure_directories();
    let defaults = QuickPhraseItem::default_phrases();
    let store = JsonLinesStorage::<QuickPhraseItem>::new(paths.phrases(), false);
    let _ = store.save(&defaults);
    PHRASE_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            st.items = defaults.clone();
            st.last_valid_cache = defaults;
            st.has_format_error = false;
            st.selected_idx = 0;
            st.scroll_offset = 0.0;
        }
    });
    record_step("QuickPhrase", "已将常用短语库重置为默认条目");
}

fn reload_phrases(st: &mut QuickPhraseState) {
    st.has_format_error = false;
    if !st.paths.phrases().exists() {
        let _ = st.storage.save(&QuickPhraseItem::default_phrases());
    }

    let report = st.storage.load();
    if !report.items.is_empty() {
        st.has_format_error = report.corrupted_count > 0;
        st.last_valid_cache = report.items.clone();
        st.items = report.items;
    } else {
        let raw = fs::read_to_string(st.paths.phrases()).unwrap_or_default();
        if !raw.trim().is_empty() {
            st.has_format_error = true;
            if !st.last_valid_cache.is_empty() {
                st.items = st.last_valid_cache.clone();
            }
        } else {
            st.last_valid_cache.clear();
            st.items.clear();
        }
    }
}

fn select_and_paste_phrase(index: usize, from_click: bool) {
    let plan = PHRASE_STATE.with(|cell| {
        let Ok(guard) = cell.try_borrow() else {
            return None;
        };
        let st = guard.as_ref()?;
        let item = st.items.get(index)?;
        Some((
            item.content.clone(),
            st.last_target_hwnd,
            st.hwnd,
            Arc::clone(&st.paste_guard),
        ))
    });
    let Some((content, target, phrase_hwnd, guard)) = plan else {
        return;
    };
    // 统一在后台线程先抢锁与全格式快照，再等左键松开并 PostMessageW 回主线程安全隐窗
    if execute_quick_phrase_seamless_paste(
        content,
        target,
        phrase_hwnd,
        WM_APP_HIDE_AFTER_PASTE,
        from_click,
        guard,
    ) {
        record_step("QuickPhrase", "已发起常用短语无痕借道上屏");
    }
}

fn open_phrases_in_notepad() {
    let paths = PHRASE_STATE.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.paths.clone()))
    });
    hide_quick_phrase_window(false);
    if let Some(p) = paths {
        ensure_phrases_file_exists(&p);
        let _ = Command::new("notepad.exe").arg(p.phrases()).spawn();
    }
}

fn edit_btn_rect(w_dip: f32, header_h: f32) -> RectF {
    RectF::new(w_dip - H_PAD - 22.0, ((header_h - 22.0) * 0.5).round(), 22.0, 22.0)
}

fn list_viewport(st: &QuickPhraseState) -> RectF {
    let hdr_h = phrase_header_h(&st.gpu);
    let top = hdr_h + 2.0 + if st.has_format_error { WARN_H } else { 0.0 };
    RectF::new(0.0, top, st.width_dip, (st.height_dip - top - 6.0).max(20.0))
}

fn render_phrases() {
    PHRASE_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return;
        };
        let Some(st) = guard.as_mut() else {
            return;
        };
        if !st.is_visible {
            return;
        }
        let vp = list_viewport(st);
        let m = st.gpu.content_metrics();
        let hdr_h = phrase_header_h(&st.gpu);
        let row_h = m.phrase_row_h;
        let content_h = st.items.len() as f32 * row_h;
        let w = st.width_dip;
        let edit_rc = edit_btn_rect(w, hdr_h);
        let h = st.height_dip;

        let Some(surf) = st.surface.as_mut() else {
            return;
        };
        let gpu = &st.gpu;
        let p = &st.palette;

        let _ = surf.render(gpu, |ctx| {
            draw_window_shell(ctx, w, h, p, false);

            let fmt_title = gpu.fmt_title();
            draw_text(
                ctx,
                "常用短语",
                &fmt_title,
                RectF::new(H_PAD, 0.0, (w - H_PAD * 2.0 - 28.0).max(60.0), hdr_h),
                p.text_primary,
            );
            let edit_prs = st.pressed_edit_btn && st.hovered_edit_btn;
            draw_icon_btn_bg(ctx, edit_rc, st.hovered_edit_btn, edit_prs, false, p);
            draw_icon_edit(
                ctx,
                &gpu.round_stroke,
                edit_rc.cx(),
                edit_rc.cy() + if edit_prs { 0.5 } else { 0.0 },
                if st.hovered_edit_btn {
                    p.accent_text
                } else {
                    p.text_secondary
                },
            );
            draw_hairline_separator(ctx, hdr_h - 1.0, w, p);

            if st.has_format_error {
                let warn_rc = RectF::new(H_PAD, hdr_h + 2.0, w - H_PAD * 2.0, WARN_H - 4.0);
                unsafe {
                    if let Ok(bg) = ctx.CreateSolidColorBrush(&p.warning_bg, None) {
                        ctx.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: warn_rc.to_d2d(),
                                radiusX: RADIUS_CONTROL,
                                radiusY: RADIUS_CONTROL,
                            },
                            &bg,
                        );
                    }
                }
                let fmt_warn = gpu.fmt_meta();
                draw_text(
                    ctx,
                    "短语文件存在格式异常，已使用上次有效缓存",
                    &fmt_warn,
                    RectF::new(warn_rc.x + 8.0, warn_rc.y, warn_rc.w - 16.0, warn_rc.h),
                    p.warning_text,
                );
            }

            unsafe {
                ctx.PushAxisAlignedClip(&vp.to_d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }
            if st.items.is_empty() {
                draw_empty_state(
                    ctx,
                    gpu,
                    vp,
                    EmptyGlyph::Phrase,
                    "暂无常用短语",
                    Some("点击右上角编辑按钮添加短语"),
                    p,
                );
            } else {
                let fmt_single = gpu.fmt_todo_single();
                let mut y = vp.y - st.scroll_offset;
                for (i, item) in st.items.iter().enumerate() {
                    if y + row_h >= vp.y && y <= vp.bottom() {
                        let is_hov = st.hovered_idx == Some(i);
                        let is_sel = st.selected_idx == i;
                        let row_rc =
                            RectF::new(H_PAD - 6.0, y + 1.0, w - (H_PAD - 6.0) * 2.0, row_h - 2.0);
                        if is_hov || is_sel {
                            draw_row_highlight(ctx, row_rc, is_sel && !is_hov, p);
                        }
                        if is_sel {
                            draw_selection_pill(ctx, row_rc, p);
                        }
                        let idx_x = H_PAD + 2.0;
                        draw_quick_pick_index(ctx, gpu, idx_x, y, row_h, i, is_sel || is_hov, p);
                        let text_x = idx_x + m.index_col_w;
                        let text_w = (w - H_PAD - text_x).max(30.0);
                        draw_text(
                            ctx,
                            &item.display_text(),
                            &fmt_single,
                            RectF::new(text_x, y, text_w, row_h),
                            p.text_primary,
                        );
                        if i + 1 < st.items.len() {
                            draw_hairline_separator(ctx, y + row_h - 0.5, w, p);
                        }
                    }
                    y += row_h;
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
                0.78,
                p,
            );
        });
    });
}

fn vk_to_digit(vk: u32) -> Option<u8> {
    if (0x31..=0x39).contains(&vk) {
        Some((vk - 0x30) as u8)
    } else if (0x61..=0x69).contains(&vk) {
        Some((vk - 0x60) as u8)
    } else {
        None
    }
}

fn ensure_class_registered() {
    PHRASE_REG.with(|flag| {
        if *flag.borrow() {
            return;
        }
        register_window_class(PHRASE_CLASS, Some(phrase_wnd_proc), false);
        *flag.borrow_mut() = true;
    });
}

unsafe extern "system" fn phrase_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLOSE => {
            hide_quick_phrase_window(true);
            LRESULT(0)
        }
        WM_PAINT => paint_window(hwnd, render_phrases),
        WM_APP_HIDE_AFTER_PASTE => {
            hide_quick_phrase_window(false);
            LRESULT(0)
        }
        // 屏蔽 Alt+1..9 系统字符默认铃声
        WM_SYSCHAR => LRESULT(0),
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam.0 as u32;
            if vk == u32::from(VK_ESCAPE.0) {
                hide_quick_phrase_window(true);
                return LRESULT(0);
            }
            // 仅在未按 Ctrl/Shift/Win 时允许主/小键盘单键 1~9（兼 Alt+1~9）直选
            let ctrl_down =
                unsafe { (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
            let shift_down = unsafe { (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
            let win_down = unsafe {
                ((GetAsyncKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0)
                    || ((GetAsyncKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0)
            };
            if !ctrl_down
                && !shift_down
                && !win_down
                && let Some(digit) = vk_to_digit(vk)
            {
                let picked = PHRASE_STATE.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|g| g.as_ref().and_then(|s| quick_pick_index(s.items.len(), digit)))
                });
                if let Some(idx) = picked {
                    select_and_paste_phrase(idx, false);
                }
                return LRESULT(0);
            }
            if vk == u32::from(VK_RETURN.0) {
                let idx = PHRASE_STATE.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|g| g.as_ref().map(|s| s.selected_idx))
                });
                if let Some(i) = idx {
                    select_and_paste_phrase(i, false);
                }
                return LRESULT(0);
            }
            if vk == u32::from(VK_UP.0) || vk == u32::from(VK_DOWN.0) {
                PHRASE_STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                        && !st.items.is_empty()
                    {
                        if vk == u32::from(VK_UP.0) {
                            st.selected_idx = st.selected_idx.saturating_sub(1);
                        } else {
                            st.selected_idx = (st.selected_idx + 1).min(st.items.len() - 1);
                        }
                        // 单轨高亮：方向键导航时清除鼠标悬停残留
                        st.hovered_idx = None;
                        ensure_selected_visible(st);
                    }
                });
                render_phrases();
                return LRESULT(0);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as u16 as i16) as f32;
            let mut client_pt = POINT {
                x: (lparam.0 & 0xFFFF) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            let pt_ok = unsafe { ScreenToClient(hwnd, &mut client_pt).as_bool() };
            PHRASE_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    let vp = list_viewport(st);
                    let row_h = phrase_row_h(&st.gpu);
                    let max_s = (st.items.len() as f32 * row_h - vp.h).max(0.0);
                    st.scroll_offset = (st.scroll_offset - delta * 0.35).clamp(0.0, max_s);
                    if pt_ok {
                        let s = st.dpi as f32 / 96.0;
                        st.hovered_idx =
                            hit_test_phrase_row(st, client_pt.x as f32 / s, client_pt.y as f32 / s);
                    }
                }
            });
            render_phrases();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            track_mouse_leave(hwnd);
            let changed = PHRASE_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                let scale = st.dpi as f32 / 96.0;
                let mx = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;

                let hdr_h = phrase_header_h(&st.gpu);
                let new_edit = edit_btn_rect(st.width_dip, hdr_h).contains(mx, my);
                let new_row = hit_test_phrase_row(st, mx, my);
                if new_edit != st.hovered_edit_btn || new_row != st.hovered_idx {
                    st.hovered_edit_btn = new_edit;
                    st.hovered_idx = new_row;
                    if let Some(i) = new_row {
                        st.selected_idx = i;
                    }
                    true
                } else {
                    false
                }
            });
            if changed {
                render_phrases();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            PHRASE_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    st.hovered_idx = None;
                    st.hovered_edit_btn = false;
                }
            });
            render_phrases();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            enum ClickAct {
                None,
                PressEdit,
                Pick(usize),
            }
            let act = PHRASE_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return ClickAct::None;
                };
                let Some(st) = guard.as_mut() else {
                    return ClickAct::None;
                };
                let scale = st.dpi as f32 / 96.0;
                let mx = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                let hdr_h = phrase_header_h(&st.gpu);
                if edit_btn_rect(st.width_dip, hdr_h).contains(mx, my) {
                    st.hovered_edit_btn = true;
                    st.pressed_edit_btn = true;
                    return ClickAct::PressEdit;
                }
                if let Some(i) = hit_test_phrase_row(st, mx, my) {
                    return ClickAct::Pick(i);
                }
                ClickAct::None
            });
            match act {
                ClickAct::PressEdit => {
                    set_window_capture(hwnd);
                    render_phrases();
                }
                ClickAct::Pick(i) => select_and_paste_phrase(i, true),
                ClickAct::None => {}
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (was_pressed, open_edit) = PHRASE_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return (false, false);
                };
                let Some(st) = guard.as_mut() else {
                    return (false, false);
                };
                if !st.pressed_edit_btn {
                    return (false, false);
                }
                st.pressed_edit_btn = false;
                let scale = st.dpi as f32 / 96.0;
                let mx = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                let hdr_h = phrase_header_h(&st.gpu);
                (true, edit_btn_rect(st.width_dip, hdr_h).contains(mx, my))
            });
            if was_pressed {
                release_window_capture();
                if open_edit {
                    open_phrases_in_notepad();
                } else {
                    render_phrases();
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let need_draw = PHRASE_STATE.with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .and_then(|mut g| {
                        g.as_mut().map(|st| {
                            let was = st.pressed_edit_btn;
                            st.pressed_edit_btn = false;
                            was
                        })
                    })
                    .unwrap_or(false)
            });
            if need_draw {
                render_phrases();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let cur_size = PHRASE_STATE.with(|cell| {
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
                PHRASE_STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                    {
                        st.dpi = new_dpi;
                        if let Some(surf) = st.surface.as_mut() {
                            let _ = surf.ensure_sized(&st.gpu, pw, ph, new_dpi, RADIUS_WINDOW);
                        }
                    }
                });
                render_phrases();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PHRASE_HWND_RAW.store(0, Ordering::Relaxed);
            set_quick_phrase_popup_visible(false);
            PHRASE_STATE.with(|cell| {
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

fn hit_test_phrase_row(st: &QuickPhraseState, mx: f32, my: f32) -> Option<usize> {
    let vp = list_viewport(st);
    if !vp.contains(mx, my) {
        return None;
    }
    let rel = my - vp.y + st.scroll_offset;
    if rel < 0.0 {
        return None;
    }
    let row_h = phrase_row_h(&st.gpu);
    let idx = (rel / row_h).floor() as usize;
    (idx < st.items.len()).then_some(idx)
}

fn ensure_selected_visible(st: &mut QuickPhraseState) {
    let vp = list_viewport(st);
    let row_h = phrase_row_h(&st.gpu);
    let max_s = (st.items.len() as f32 * row_h - vp.h).max(0.0);
    let top = st.selected_idx as f32 * row_h;
    let bottom = top + row_h;
    if top < st.scroll_offset {
        st.scroll_offset = top;
    } else if bottom > st.scroll_offset + vp.h {
        st.scroll_offset = bottom - vp.h;
    }
    st.scroll_offset = st.scroll_offset.clamp(0.0, max_s);
}
