//! 偏好设置窗口（尺寸随全局 4 档字号自适应缩放，`Topmost`，居中，用完即毁；4 张卡片完整覆盖 22 项配置与开机自启、7 组 3 项限高滚动下拉实时预览与未保存回滚、热键捕获冲突校验与失焦保护、重置布局 `1.5s` 反馈）。

use std::cell::RefCell;
use std::process::Command;
use std::rc::Rc;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowRect, KillTimer, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow,
    WA_INACTIVE, WM_ACTIVATE, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_TIMER, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::domain::hotkey::{
    HotkeyDescriptor, format_quick_phrase_trigger_pair, is_valid_quick_phrase_trigger_vk,
    normalize_quick_phrase_trigger_key, vk_to_name,
};
use crate::domain::model::{
    AppSettings, FONT_SIZE_EXTRA_LARGE, FONT_SIZE_LARGE, FONT_SIZE_SMALL, FONT_SIZE_STANDARD,
    normalize_content_font_size,
};
use crate::platform::hooks::{
    MOD_MASK_ALT, MOD_MASK_CTRL, MOD_MASK_SHIFT, MOD_MASK_WIN, set_hotkey_capturing,
};
use crate::platform::theme_sys::{ThemePalette, is_auto_start_enabled, set_auto_start};
use crate::platform::win_layer::{monitor_work_area_for_hwnd_px, monitor_work_area_for_point_px};
use crate::storage::paths::AppPaths;
use crate::ui::backdrop::apply_window_backdrop;
use crate::ui::gpu::{ContentTypography, SharedGpu};
use crate::ui::surface::WindowSurface;
use crate::ui::tokens::{H_PAD, RADIUS_CONTROL, RADIUS_WINDOW, draw_icon_close};
use crate::ui::widgets::{
    RectF, draw_card, draw_checkbox, draw_hairline_separator, draw_icon_btn_bg, draw_input_frame,
    draw_pill_button, draw_text, draw_thin_scrollbar, draw_window_shell,
};
use crate::ui::windows::quick_phrase::{ensure_phrases_file_exists, reset_default_phrases};
use crate::ui::windows::todo_main::set_preferences_window_open;
use crate::ui::windows::window_shell::{
    apply_wm_dpichanged, begin_caption_drag_and_clamp, center_rect_on_primary_px, paint_window,
    register_window_class, sync_window_dpi_size, track_mouse_leave,
};

const SETTINGS_CLASS: PCWSTR = w!("WinKit_SettingsWindow_v3");
const TITLE_H: f32 = 40.0;
const DROPDOWN_MAX_VISIBLE: usize = 3;
const DROPDOWN_PAD_Y: f32 = 3.0;

const TIMER_RESET_BOUNDS_FEEDBACK: usize = 401;
const TIMER_RESET_PHRASES_FEEDBACK: usize = 402;
const TIMER_CLEAR_CLIPBOARD_FEEDBACK: usize = 403;

// 7 组精确下拉档位
const RETENTION_OPTS: &[(&str, i32)] = &[
    ("30 天", 30),
    ("60 天", 60),
    ("90 天", 90),
    ("180 天", 180),
];
const PASTE_MAX_OPTS: &[(&str, i32)] = &[
    ("100 条", 100),
    ("200 条", 200),
    ("300 条", 300),
    ("400 条", 400),
    ("500 条", 500),
];
const IMG_DAYS_OPTS: &[(&str, i32)] = &[
    ("7 天", 7),
    ("15 天", 15),
    ("30 天", 30),
    ("60 天", 60),
];
const IMG_MB_OPTS: &[(&str, i32)] = &[
    ("50 MB", 50),
    ("100 MB", 100),
    ("200 MB", 200),
    ("500 MB", 500),
    ("1 GB", 1024),
];
const THEME_OPTS: &[(&str, &str)] = &[
    ("跟随系统", "System"),
    ("浅色", "Light"),
    ("深色", "Dark"),
];
const OPACITY_OPTS: &[(&str, i32)] = &[
    ("40%", 40),
    ("60%", 60),
    ("70%", 70),
    ("80%", 80),
    ("90%", 90),
    ("100%", 100),
];
const FONT_SIZE_OPTS: &[(&str, i32)] = &[
    ("小", FONT_SIZE_SMALL),
    ("标准", FONT_SIZE_STANDARD),
    ("大", FONT_SIZE_LARGE),
    ("特大", FONT_SIZE_EXTRA_LARGE),
];

/// 主题、不透明度与内容字号实时预览回调签名别名。
pub type ThemePreviewCallback = Rc<dyn Fn(&str, i32, i32)>;

/// 偏好设置窗口与主应用协调回调。
pub struct SettingsCallbacks {
    pub on_preview_theme: ThemePreviewCallback,
    pub on_save_settings: Rc<dyn Fn(AppSettings)>,
    pub on_reset_todo_bounds: Rc<dyn Fn()>,
    pub on_clear_clipboard_unpinned: Rc<dyn Fn()>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DropdownKind {
    RetentionDays,
    PasteMaxItems,
    ImageDays,
    ImageMaxMb,
    ThemeMode,
    Opacity,
    ContentFontSize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HotkeyField {
    Todo,
    Clipboard,
    QuickPhraseTrigger,
}

struct HitItem {
    id: ControlId,
    rect: RectF,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlId {
    HkTodo,
    ChkTodoExpand,
    ChkTodoPass,
    ChkTrayDbl,
    CmbRetention,
    BtnResetBounds,
    ChkQuickPhrase,
    HkQuickPhraseTrigger,
    BtnEditPhrases,
    BtnResetPhrases,
    HkClipboard,
    ChkPasteMon,
    ChkPasteDedup,
    ChkPasteMoveTop,
    ChkPasteScroll,
    CmbPasteMax,
    CmbImgDays,
    CmbImgMb,
    BtnClearClipboard,
    CmbTheme,
    CmbOpacity,
    CmbFontSize,
    ChkAutoStart,
}

impl ControlId {
    fn dropdown_kind(self) -> Option<DropdownKind> {
        match self {
            Self::CmbRetention => Some(DropdownKind::RetentionDays),
            Self::CmbPasteMax => Some(DropdownKind::PasteMaxItems),
            Self::CmbImgDays => Some(DropdownKind::ImageDays),
            Self::CmbImgMb => Some(DropdownKind::ImageMaxMb),
            Self::CmbTheme => Some(DropdownKind::ThemeMode),
            Self::CmbOpacity => Some(DropdownKind::Opacity),
            Self::CmbFontSize => Some(DropdownKind::ContentFontSize),
            _ => None,
        }
    }
}

struct SettingsState {
    hwnd: HWND,
    dpi: u32,
    win_w: f32,
    win_h: f32,
    gpu: Rc<SharedGpu>,
    surface: Option<WindowSurface>,
    paths: AppPaths,
    callbacks: SettingsCallbacks,

    original_settings: AppSettings,
    draft: AppSettings,
    auto_start: bool,
    palette: ThemePalette,
    saved: bool,

    scroll_offset: f32,
    content_height: f32,
    capturing: Option<HotkeyField>,
    open_dropdown: Option<(DropdownKind, RectF)>,
    dropdown_scroll: f32,
    hovered_dropdown_opt: Option<usize>,
    hovered_control: Option<ControlId>,
    hovered_close: bool,
    hovered_reset_def: bool,
    hovered_save: bool,
    bounds_reset_feedback: bool,
    phrases_reset_feedback: bool,
    clipboard_clear_feedback: bool,
    error_message: Option<String>,
    hit_items: Vec<HitItem>,
}

thread_local! {
    static SETTINGS_STATE: RefCell<Option<SettingsState>> = const { RefCell::new(None) };
    static SETTINGS_REG: RefCell<bool> = const { RefCell::new(false) };
}

fn clamped_settings_size(m: &ContentTypography, work_h_dip: f32) -> (f32, f32) {
    let win_w = m.settings_w;
    let win_h = m.settings_h.min((work_h_dip - 24.0).max(400.0));
    (win_w, win_h)
}

fn footer_h(m: &ContentTypography) -> f32 {
    m.settings_ctrl_h + 26.0
}

fn group_header_step(m: &ContentTypography) -> f32 {
    (m.body_sm_font + 10.0).round()
}

fn estimate_content_height(m: &ContentTypography) -> f32 {
    4.0 * group_header_step(m) + 22.0 * m.settings_row_h + 4.0 * 12.0 + 3.0 * 12.0 + 16.0
}

/// 打开或激活偏好设置窗口（用完即毁）。
pub fn show_settings_window(
    gpu: Rc<SharedGpu>,
    current_settings: AppSettings,
    palette: ThemePalette,
    paths: AppPaths,
    callbacks: SettingsCallbacks,
) {
    let existing = SETTINGS_STATE.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.hwnd))
    });
    if let Some(hwnd) = existing {
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }

    ensure_class_registered();
    set_preferences_window_open(true);

    let m = gpu.content_metrics();
    let (prim_work, prim_scale) = monitor_work_area_for_point_px(POINT { x: 0, y: 0 });
    let (win_w, win_h) =
        clamped_settings_size(&m, prim_work.height() as f32 / prim_scale.max(1.0));
    let (x, y, w_px, h_px, init_dpi) = center_rect_on_primary_px(win_w, win_h);

    let hwnd = unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let Ok(h) = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            SETTINGS_CLASS,
            w!("WinKit 偏好设置"),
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
            set_preferences_window_open(false);
            return;
        };
        h
    };

    let actual_dpi = sync_window_dpi_size(hwnd, win_w, win_h, init_dpi);
    let actual_scale = actual_dpi as f32 / 96.0;
    let phys_w = (win_w * actual_scale).round() as u32;
    let phys_h = (win_h * actual_scale).round() as u32;

    let mut surface = WindowSurface::new(&gpu, hwnd).ok();
    if let Some(surf) = surface.as_mut() {
        let _ = surf.ensure_sized(&gpu, phys_w, phys_h, actual_dpi, RADIUS_WINDOW);
    }

    let state = SettingsState {
        hwnd,
        dpi: actual_dpi,
        win_w,
        win_h,
        gpu,
        surface,
        paths,
        callbacks,
        original_settings: current_settings.clone(),
        draft: current_settings,
        auto_start: is_auto_start_enabled(),
        palette,
        saved: false,
        scroll_offset: 0.0,
        content_height: estimate_content_height(&m),
        capturing: None,
        open_dropdown: None,
        dropdown_scroll: 0.0,
        hovered_dropdown_opt: None,
        hovered_control: None,
        hovered_close: false,
        hovered_reset_def: false,
        hovered_save: false,
        bounds_reset_feedback: false,
        phrases_reset_feedback: false,
        clipboard_clear_feedback: false,
        error_message: None,
        hit_items: Vec::new(),
    };

    SETTINGS_STATE.with(|cell| {
        *cell.borrow_mut() = Some(state);
    });

    apply_window_backdrop(hwnd, palette.is_dark);
    render_settings();
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

/// 接收低级键盘钩子捕获的热键（`WM_APP_KEY_CAPTURED`）。
pub fn handle_settings_hotkey_captured(vk: u32, mod_mask: isize) {
    let updated = SETTINGS_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(st) = guard.as_mut() else {
            return false;
        };
        let Some(field) = st.capturing else {
            return false;
        };
        if field == HotkeyField::QuickPhraseTrigger {
            if mod_mask != 0 || !is_valid_quick_phrase_trigger_vk(vk) {
                st.error_message = Some("连击触发键需为单个字母、数字或标点键（无需修饰键）".into());
                return true;
            }
            if let Some(key_name) = vk_to_name(vk) {
                st.draft.quick_phrase_trigger_key = key_name.to_string();
                st.error_message = None;
                st.capturing = None;
                set_hotkey_capturing(false);
                return true;
            }
            return false;
        }
        let desc = HotkeyDescriptor {
            vk_code: vk,
            win: (mod_mask & MOD_MASK_WIN) != 0,
            ctrl: (mod_mask & MOD_MASK_CTRL) != 0,
            alt: (mod_mask & MOD_MASK_ALT) != 0,
            shift: (mod_mask & MOD_MASK_SHIFT) != 0,
        };
        if !desc.has_valid_modifier_or_function_key() {
            st.error_message = Some("快捷键需包含修饰键（Ctrl/Alt/Shift/Win）或功能键 F1~F24".into());
            return true;
        }
        if let Some(formatted) = desc.format() {
            match field {
                HotkeyField::Todo => st.draft.hotkey_todo_top_toggle = formatted,
                HotkeyField::Clipboard => st.draft.hotkey_clipboard_toggle = formatted,
                HotkeyField::QuickPhraseTrigger => {}
            }
            st.error_message = None;
            st.capturing = None;
            set_hotkey_capturing(false);
            return true;
        }
        false
    });
    if updated {
        render_settings();
    }
}

/// 刷新偏好设置窗口自身色板与全局字号缩放尺寸（如实时预览主题或字号变化）。
pub fn update_settings_theme(palette: ThemePalette) {
    let info = SETTINGS_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        st.palette = palette;
        let m = st.gpu.content_metrics();
        let (work_px, mon_scale) = monitor_work_area_for_hwnd_px(st.hwnd);
        let (new_w, new_h) =
            clamped_settings_size(&m, work_px.height() as f32 / mon_scale.max(1.0));
        let mut resize_req = None;
        if (new_w - st.win_w).abs() > 0.5 || (new_h - st.win_h).abs() > 0.5 {
            st.win_w = new_w;
            st.win_h = new_h;
            st.open_dropdown = None;
            st.dropdown_scroll = 0.0;
            st.hovered_dropdown_opt = None;
            let scale = st.dpi as f32 / 96.0;
            let pw = (new_w * scale).round().max(1.0) as i32;
            let ph = (new_h * scale).round().max(1.0) as i32;
            if let Some(surf) = st.surface.as_mut() {
                let _ = surf.ensure_sized(&st.gpu, pw as u32, ph as u32, st.dpi, RADIUS_WINDOW);
            }
            resize_req = Some((pw, ph, work_px));
        }
        st.content_height = estimate_content_height(&m);
        let max_s = (st.content_height - viewport_rect(st.win_w, st.win_h, &m).h).max(0.0);
        st.scroll_offset = st.scroll_offset.clamp(0.0, max_s);
        Some((st.hwnd, resize_req))
    });
    if let Some((hwnd, resize_req)) = info {
        if let Some((pw, ph, work_px)) = resize_req {
            let mut rc = RECT::default();
            let (nx, ny) = if unsafe { GetWindowRect(hwnd, &mut rc).is_ok() } {
                let cx = (rc.left + rc.right) / 2;
                let cy = (rc.top + rc.bottom) / 2;
                let x = (cx - pw / 2).clamp(work_px.left, (work_px.right - pw).max(work_px.left));
                let y = (cy - ph / 2).clamp(work_px.top, (work_px.bottom - ph).max(work_px.top));
                (x, y)
            } else {
                (work_px.left + (work_px.width() - pw) / 2, work_px.top + (work_px.height() - ph) / 2)
            };
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    nx,
                    ny,
                    pw,
                    ph,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        apply_window_backdrop(hwnd, palette.is_dark);
        render_settings();
    }
}

/// 主动关闭并销毁偏好设置窗口。
pub fn close_settings_window() {
    let hwnd = SETTINGS_STATE.with(|cell| {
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

fn close_btn_rect(win_w: f32) -> RectF {
    RectF::new(win_w - H_PAD - 26.0, 7.0, 26.0, 26.0)
}

fn footer_btn_w(m: &ContentTypography) -> f32 {
    (80.0 * (m.body_sm_font / 12.0)).round()
}

fn footer_save_rect(win_w: f32, win_h: f32, m: &ContentTypography) -> RectF {
    let fh = footer_h(m);
    let bw = footer_btn_w(m);
    RectF::new(win_w - H_PAD - bw, win_h - fh + 13.0, bw, m.settings_ctrl_h)
}

fn footer_reset_rect(win_w: f32, win_h: f32, m: &ContentTypography) -> RectF {
    let save_rc = footer_save_rect(win_w, win_h, m);
    let bw = footer_btn_w(m);
    RectF::new(save_rc.x - 10.0 - bw, save_rc.y, bw, m.settings_ctrl_h)
}

fn viewport_rect(win_w: f32, win_h: f32, m: &ContentTypography) -> RectF {
    let fh = footer_h(m);
    RectF::new(0.0, TITLE_H, win_w, (win_h - TITLE_H - fh).max(80.0))
}

fn label_for_i32<'a>(opts: &[(&'a str, i32)], value: i32) -> &'a str {
    opts.iter()
        .find(|(_, v)| *v == value)
        .map(|(l, _)| *l)
        .unwrap_or(opts[0].0)
}

fn label_for_str<'a>(opts: &[(&'a str, &str)], value: &str) -> &'a str {
    opts.iter()
        .find(|(_, v)| *v == value)
        .map(|(l, _)| *l)
        .unwrap_or(opts[0].0)
}

fn dropdown_labels(kind: DropdownKind) -> Vec<&'static str> {
    match kind {
        DropdownKind::RetentionDays => RETENTION_OPTS.iter().map(|(l, _)| *l).collect(),
        DropdownKind::PasteMaxItems => PASTE_MAX_OPTS.iter().map(|(l, _)| *l).collect(),
        DropdownKind::ImageDays => IMG_DAYS_OPTS.iter().map(|(l, _)| *l).collect(),
        DropdownKind::ImageMaxMb => IMG_MB_OPTS.iter().map(|(l, _)| *l).collect(),
        DropdownKind::ThemeMode => THEME_OPTS.iter().map(|(l, _)| *l).collect(),
        DropdownKind::Opacity => OPACITY_OPTS.iter().map(|(l, _)| *l).collect(),
        DropdownKind::ContentFontSize => FONT_SIZE_OPTS.iter().map(|(l, _)| *l).collect(),
    }
}

fn current_dropdown_selected_index(draft: &AppSettings, kind: DropdownKind) -> usize {
    match kind {
        DropdownKind::RetentionDays => RETENTION_OPTS
            .iter()
            .position(|(_, v)| *v == draft.recycle_bin_retention_days)
            .unwrap_or(0),
        DropdownKind::PasteMaxItems => PASTE_MAX_OPTS
            .iter()
            .position(|(_, v)| *v == draft.paste_max_items)
            .unwrap_or(0),
        DropdownKind::ImageDays => IMG_DAYS_OPTS
            .iter()
            .position(|(_, v)| *v == draft.clipboard_image_retention_days)
            .unwrap_or(0),
        DropdownKind::ImageMaxMb => IMG_MB_OPTS
            .iter()
            .position(|(_, v)| *v == draft.clipboard_image_max_storage_mb)
            .unwrap_or(0),
        DropdownKind::ThemeMode => THEME_OPTS
            .iter()
            .position(|(_, v)| *v == draft.theme_mode)
            .unwrap_or(0),
        DropdownKind::Opacity => OPACITY_OPTS
            .iter()
            .position(|(_, v)| *v == draft.window_opacity)
            .unwrap_or(0),
        DropdownKind::ContentFontSize => {
            let norm = normalize_content_font_size(draft.content_font_size);
            FONT_SIZE_OPTS
                .iter()
                .position(|(_, v)| *v == norm)
                .unwrap_or(0)
        }
    }
}

fn dropdown_max_scroll(count: usize, item_h: f32) -> f32 {
    let visible = count.min(DROPDOWN_MAX_VISIBLE) as f32;
    ((count as f32 - visible) * item_h).max(0.0)
}

fn dropdown_initial_scroll(selected_idx: usize, count: usize, item_h: f32) -> f32 {
    let max_s = dropdown_max_scroll(count, item_h);
    if max_s <= 0.0 {
        return 0.0;
    }
    let center_offset = ((selected_idx as f32) - 1.0) * item_h;
    center_offset.clamp(0.0, max_s)
}

fn dropdown_popup_rect(anchor: RectF, count: usize, item_h: f32, win_h: f32) -> RectF {
    let visible_count = count.clamp(1, DROPDOWN_MAX_VISIBLE) as f32;
    let total_h = visible_count * item_h + DROPDOWN_PAD_Y * 2.0;
    let mut top = anchor.bottom() + 2.0;
    if top + total_h > win_h - 8.0 {
        top = (anchor.y - total_h - 2.0).max(TITLE_H + 4.0);
    }
    RectF::new(anchor.x, top, anchor.w, total_h)
}

fn dropdown_hit_option(
    pop: RectF,
    count: usize,
    scroll: f32,
    item_h: f32,
    mx: f32,
    my: f32,
) -> Option<usize> {
    if !pop.contains(mx, my) {
        return None;
    }
    let inner_top = pop.y + DROPDOWN_PAD_Y;
    let inner_bottom = pop.bottom() - DROPDOWN_PAD_Y;
    if my < inner_top || my > inner_bottom {
        return None;
    }
    let idx = ((my - inner_top + scroll) / item_h).floor() as isize;
    if idx >= 0 && (idx as usize) < count {
        Some(idx as usize)
    } else {
        None
    }
}

fn render_settings() {
    SETTINGS_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return;
        };
        let Some(st) = guard.as_mut() else {
            return;
        };
        let m = st.gpu.content_metrics();
        let win_w = st.win_w;
        let win_h = st.win_h;
        let fh = footer_h(&m);
        let row_h = m.settings_row_h;
        let ctrl_h = m.settings_ctrl_h;
        let dd_item_h = m.settings_dd_item_h;
        let grp_step = group_header_step(&m);
        let grp_label_h = (m.body_sm_font + 6.0).round();
        let k = m.body_sm_font / 12.0;

        let vp = viewport_rect(win_w, win_h, &m);
        let est_h = estimate_content_height(&m);
        let max_s = (est_h - vp.h).max(0.0);
        st.scroll_offset = st.scroll_offset.clamp(0.0, max_s);
        let scroll = st.scroll_offset;
        let card_x = H_PAD;
        let card_w = win_w - H_PAD * 2.0;

        // 在独立局部集合中构建命中表；仅当本帧实际渲染成功才提交，防止设备暂不可用时清空旧命中表
        let mut hits: Vec<HitItem> = Vec::with_capacity(24);
        let mut final_content_h = 0.0f32;
        let mut rendered = false;

        let Some(surf) = st.surface.as_mut() else {
            return;
        };
        let gpu = &st.gpu;
        let p = &st.palette;

        let fmt_title = gpu.fmt_title();
        let fmt_bold = gpu.fmt_body_sm_bold();
        let fmt_body = gpu.fmt_body_sm();
        let fmt_meta_wrap = gpu.fmt_meta_wrap();

        let _ = surf.render(gpu, |ctx| {
            hits.clear();
            rendered = true;
            draw_window_shell(ctx, win_w, win_h, p, false);

            // 顶栏
            draw_text(
                ctx,
                "偏好设置",
                &fmt_title,
                RectF::new(H_PAD, 0.0, (win_w - H_PAD * 2.0 - 34.0).max(120.0), TITLE_H),
                p.text_primary,
            );
            let close_rc = close_btn_rect(win_w);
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

            // 内容滚动区
            unsafe {
                ctx.PushAxisAlignedClip(&vp.to_d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }

            let mut y = vp.y + 8.0 - scroll;
            let start_y = y;

            // ── 分组 1：待办清单 ──
            draw_text(ctx, "待办清单", &fmt_bold, RectF::new(card_x + 2.0, y, card_w, grp_label_h), p.text_primary);
            y += grp_step;
            let card1_h = 6.0 * row_h + 12.0;
            draw_card(ctx, RectF::new(card_x, y, card_w, card1_h), p);
            let mut ry = y + 6.0;

            // 1.1 待办热键
            let hk1_rc = draw_hotkey_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "唤出/隐藏待办清单快捷键",
                if st.capturing == Some(HotkeyField::Todo) { "请按下快捷键..." } else { &st.draft.hotkey_todo_top_toggle },
                st.capturing == Some(HotkeyField::Todo),
                st.hovered_control == Some(ControlId::HkTodo),
            );
            hits.push(HitItem { id: ControlId::HkTodo, rect: hk1_rc });
            ry += row_h;
            // 1.2 展开显示
            let c1 = draw_check_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "待办内容展开显示",
                st.draft.todo_expanded_display, st.hovered_control == Some(ControlId::ChkTodoExpand),
            );
            hits.push(HitItem { id: ControlId::ChkTodoExpand, rect: c1 });
            ry += row_h;
            // 1.3 穿透模式
            let c2 = draw_check_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "穿透模式",
                st.draft.todo_is_pass_through, st.hovered_control == Some(ControlId::ChkTodoPass),
            );
            hits.push(HitItem { id: ControlId::ChkTodoPass, rect: c2 });
            ry += row_h;
            // 1.4 双击托盘
            let c3 = draw_check_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "双击托盘唤出待办清单",
                st.draft.tray_double_click_todo_enabled, st.hovered_control == Some(ControlId::ChkTrayDbl),
            );
            hits.push(HitItem { id: ControlId::ChkTrayDbl, rect: c3 });
            ry += row_h;
            // 1.5 历史保留天数
            let d1 = draw_dropdown_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "历史记录保留天数",
                label_for_i32(RETENTION_OPTS, st.draft.recycle_bin_retention_days),
                st.open_dropdown.is_some_and(|(k, _)| k == DropdownKind::RetentionDays),
                st.hovered_control == Some(ControlId::CmbRetention),
            );
            hits.push(HitItem { id: ControlId::CmbRetention, rect: d1 });
            ry += row_h;
            // 1.6 重置布局按钮
            let action_btn_w = (72.0 * k).round();
            let rb_rc = RectF::new(
                card_x + card_w - 12.0 - action_btn_w,
                ry + (row_h - ctrl_h) * 0.5,
                action_btn_w,
                ctrl_h,
            );
            draw_row_labels(
                ctx,
                gpu,
                p,
                card_x + 12.0,
                ry,
                (rb_rc.x - (card_x + 12.0) - 8.0).max(80.0),
                row_h,
                "重置待办窗口布局",
            );
            draw_pill_button(
                ctx, gpu, rb_rc,
                if st.bounds_reset_feedback { "已重置" } else { "重置布局" },
                false,
                st.hovered_control == Some(ControlId::BtnResetBounds),
                st.bounds_reset_feedback,
                p,
            );
            hits.push(HitItem { id: ControlId::BtnResetBounds, rect: rb_rc });
            y += card1_h + 12.0;

            // ── 分组 2：常用短语 ──
            draw_text(ctx, "常用短语", &fmt_bold, RectF::new(card_x + 2.0, y, card_w, grp_label_h), p.text_primary);
            y += grp_step;
            let card2_h = 3.0 * row_h + 12.0;
            draw_card(ctx, RectF::new(card_x, y, card_w, card2_h), p);
            ry = y + 6.0;
            let qp_pair = format_quick_phrase_trigger_pair(&st.draft.quick_phrase_trigger_key);
            let qp_title = format!("启用连续输入 {qp_pair} 呼出短语");
            let c4 = draw_check_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                &qp_title,
                st.draft.quick_phrase_enabled, st.hovered_control == Some(ControlId::ChkQuickPhrase),
            );
            hits.push(HitItem { id: ControlId::ChkQuickPhrase, rect: c4 });
            ry += row_h;
            let hk_qp_rc = draw_hotkey_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "连击触发字符",
                if st.capturing == Some(HotkeyField::QuickPhraseTrigger) {
                    "请按单个字符..."
                } else {
                    &qp_pair
                },
                st.capturing == Some(HotkeyField::QuickPhraseTrigger),
                st.hovered_control == Some(ControlId::HkQuickPhraseTrigger),
            );
            hits.push(HitItem { id: ControlId::HkQuickPhraseTrigger, rect: hk_qp_rc });
            ry += row_h;
            let small_btn_w = (58.0 * k).round();
            let btn_y = ry + (row_h - ctrl_h) * 0.5;
            let rp_rc = RectF::new(card_x + card_w - 12.0 - small_btn_w, btn_y, small_btn_w, ctrl_h);
            let ep_rc = RectF::new(rp_rc.x - 6.0 - small_btn_w, btn_y, small_btn_w, ctrl_h);
            draw_row_labels(
                ctx,
                gpu,
                p,
                card_x + 12.0,
                ry,
                (ep_rc.x - (card_x + 12.0) - 8.0).max(80.0),
                row_h,
                "短语库管理",
            );
            draw_pill_button(ctx, gpu, ep_rc, "编辑", false, st.hovered_control == Some(ControlId::BtnEditPhrases), false, p);
            draw_pill_button(
                ctx, gpu, rp_rc,
                if st.phrases_reset_feedback { "已重置" } else { "重置" },
                false,
                st.hovered_control == Some(ControlId::BtnResetPhrases),
                st.phrases_reset_feedback,
                p,
            );
            hits.push(HitItem { id: ControlId::BtnEditPhrases, rect: ep_rc });
            hits.push(HitItem { id: ControlId::BtnResetPhrases, rect: rp_rc });
            y += card2_h + 12.0;

            // ── 分组 3：剪贴板 ──
            draw_text(ctx, "剪贴板", &fmt_bold, RectF::new(card_x + 2.0, y, card_w, grp_label_h), p.text_primary);
            y += grp_step;
            let card3_h = 9.0 * row_h + 12.0;
            draw_card(ctx, RectF::new(card_x, y, card_w, card3_h), p);
            ry = y + 6.0;
            let hk2_rc = draw_hotkey_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "唤出剪贴板快捷键",
                if st.capturing == Some(HotkeyField::Clipboard) { "请按下快捷键..." } else { &st.draft.hotkey_clipboard_toggle },
                st.capturing == Some(HotkeyField::Clipboard),
                st.hovered_control == Some(ControlId::HkClipboard),
            );
            hits.push(HitItem { id: ControlId::HkClipboard, rect: hk2_rc });
            ry += row_h;
            let c5 = draw_check_row(ctx, gpu, p, &m, card_x, card_w, ry, "启用剪贴板监听与记录", st.draft.paste_enable_monitoring, st.hovered_control == Some(ControlId::ChkPasteMon));
            hits.push(HitItem { id: ControlId::ChkPasteMon, rect: c5 });
            ry += row_h;
            let c6 = draw_check_row(ctx, gpu, p, &m, card_x, card_w, ry, "启用历史文本自动去重", st.draft.paste_enable_text_deduplication, st.hovered_control == Some(ControlId::ChkPasteDedup));
            hits.push(HitItem { id: ControlId::ChkPasteDedup, rect: c6 });
            ry += row_h;
            let c_move_top = draw_check_row(ctx, gpu, p, &m, card_x, card_w, ry, "粘贴文本后自动移至顶部", st.draft.paste_move_to_top_on_use, st.hovered_control == Some(ControlId::ChkPasteMoveTop));
            hits.push(HitItem { id: ControlId::ChkPasteMoveTop, rect: c_move_top });
            ry += row_h;
            let c7 = draw_check_row(ctx, gpu, p, &m, card_x, card_w, ry, "记忆剪贴板列表滚动位置", st.draft.paste_remember_scroll_position, st.hovered_control == Some(ControlId::ChkPasteScroll));
            hits.push(HitItem { id: ControlId::ChkPasteScroll, rect: c7 });
            ry += row_h;
            let d2 = draw_dropdown_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "文本记录保留条数",
                label_for_i32(PASTE_MAX_OPTS, st.draft.paste_max_items),
                st.open_dropdown.is_some_and(|(k, _)| k == DropdownKind::PasteMaxItems),
                st.hovered_control == Some(ControlId::CmbPasteMax),
            );
            hits.push(HitItem { id: ControlId::CmbPasteMax, rect: d2 });
            ry += row_h;
            let d3 = draw_dropdown_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "图片历史保留天数",
                label_for_i32(IMG_DAYS_OPTS, st.draft.clipboard_image_retention_days),
                st.open_dropdown.is_some_and(|(k, _)| k == DropdownKind::ImageDays),
                st.hovered_control == Some(ControlId::CmbImgDays),
            );
            hits.push(HitItem { id: ControlId::CmbImgDays, rect: d3 });
            ry += row_h;
            let d4 = draw_dropdown_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "图片最大存储空间",
                label_for_i32(IMG_MB_OPTS, st.draft.clipboard_image_max_storage_mb),
                st.open_dropdown.is_some_and(|(k, _)| k == DropdownKind::ImageMaxMb),
                st.hovered_control == Some(ControlId::CmbImgMb),
            );
            hits.push(HitItem { id: ControlId::CmbImgMb, rect: d4 });
            ry += row_h;
            let cc_rc = RectF::new(
                card_x + card_w - 12.0 - action_btn_w,
                ry + (row_h - ctrl_h) * 0.5,
                action_btn_w,
                ctrl_h,
            );
            draw_row_labels(
                ctx,
                gpu,
                p,
                card_x + 12.0,
                ry,
                (cc_rc.x - (card_x + 12.0) - 8.0).max(80.0),
                row_h,
                "清空剪贴板历史",
            );
            draw_pill_button(
                ctx,
                gpu,
                cc_rc,
                if st.clipboard_clear_feedback { "已清空" } else { "清空历史" },
                false,
                st.hovered_control == Some(ControlId::BtnClearClipboard),
                st.clipboard_clear_feedback,
                p,
            );
            hits.push(HitItem { id: ControlId::BtnClearClipboard, rect: cc_rc });
            y += card3_h + 12.0;

            // ── 分组 4：常规与外观 ──
            draw_text(ctx, "常规与外观", &fmt_bold, RectF::new(card_x + 2.0, y, card_w, grp_label_h), p.text_primary);
            y += grp_step;
            let card4_h = 4.0 * row_h + 12.0;
            draw_card(ctx, RectF::new(card_x, y, card_w, card4_h), p);
            ry = y + 6.0;
            let d5 = draw_dropdown_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "颜色主题",
                label_for_str(THEME_OPTS, &st.draft.theme_mode),
                st.open_dropdown.is_some_and(|(k, _)| k == DropdownKind::ThemeMode),
                st.hovered_control == Some(ControlId::CmbTheme),
            );
            hits.push(HitItem { id: ControlId::CmbTheme, rect: d5 });
            ry += row_h;
            let d6 = draw_dropdown_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "窗口不透明度",
                label_for_i32(OPACITY_OPTS, st.draft.window_opacity),
                st.open_dropdown.is_some_and(|(k, _)| k == DropdownKind::Opacity),
                st.hovered_control == Some(ControlId::CmbOpacity),
            );
            hits.push(HitItem { id: ControlId::CmbOpacity, rect: d6 });
            ry += row_h;
            let d7 = draw_dropdown_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "字体大小",
                label_for_i32(FONT_SIZE_OPTS, normalize_content_font_size(st.draft.content_font_size)),
                st.open_dropdown.is_some_and(|(k, _)| k == DropdownKind::ContentFontSize),
                st.hovered_control == Some(ControlId::CmbFontSize),
            );
            hits.push(HitItem { id: ControlId::CmbFontSize, rect: d7 });
            ry += row_h;
            let c8 = draw_check_row(ctx, gpu, p, &m, card_x, card_w, ry, "开机时自动启动 WinKit", st.auto_start, st.hovered_control == Some(ControlId::ChkAutoStart));
            hits.push(HitItem { id: ControlId::ChkAutoStart, rect: c8 });
            y += card4_h + 16.0;

            final_content_h = y - start_y;

            unsafe {
                ctx.PopAxisAlignedClip();
            }

            draw_thin_scrollbar(
                ctx,
                RectF::new(win_w - 8.0, vp.y, 7.0, vp.h),
                st.scroll_offset,
                final_content_h,
                0.8,
                p,
            );

            // 底部分割线与双行防截断错误提示 + 按钮栏
            draw_hairline_separator(ctx, win_h - fh, win_w, p);
            let reset_rc = footer_reset_rect(win_w, win_h, &m);
            let save_rc = footer_save_rect(win_w, win_h, &m);
            if let Some(err) = st.error_message.as_deref() {
                draw_text(
                    ctx,
                    err,
                    &fmt_meta_wrap,
                    RectF::new(
                        H_PAD,
                        win_h - fh + 6.0,
                        (reset_rc.x - H_PAD - 8.0).max(80.0),
                        fh - 12.0,
                    ),
                    p.error_text,
                );
            }
            draw_pill_button(ctx, gpu, reset_rc, "恢复默认", false, st.hovered_reset_def, false, p);
            draw_pill_button(ctx, gpu, save_rc, "保 存", true, st.hovered_save, false, p);

            // 置于所有裁剪区与底栏之后的最顶层叠加绘制展开下拉浮层菜单（最多展示 3 项，超出可滚轮滚动）
            if let Some((kind, anchor)) = st.open_dropdown {
                let labels = dropdown_labels(kind);
                let pop_rc = dropdown_popup_rect(anchor, labels.len(), dd_item_h, win_h);
                let scrollable = labels.len() > DROPDOWN_MAX_VISIBLE;
                let max_dd_scroll = dropdown_max_scroll(labels.len(), dd_item_h);
                let dd_scroll = st.dropdown_scroll.clamp(0.0, max_dd_scroll);
                let sel_idx = current_dropdown_selected_index(&st.draft, kind);
                unsafe {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: pop_rc.to_d2d(),
                        radiusX: RADIUS_CONTROL,
                        radiusY: RADIUS_CONTROL,
                    };
                    if let Ok(b) = ctx.CreateSolidColorBrush(&p.dropdown_bg, None) {
                        ctx.FillRoundedRectangle(&rr, &b);
                    }
                    if let Ok(b) = ctx.CreateSolidColorBrush(&p.window_border, None) {
                        ctx.DrawRoundedRectangle(&rr, &b, 1.0, None);
                    }
                }
                let inner_clip = RectF::new(
                    pop_rc.x + 1.0,
                    pop_rc.y + DROPDOWN_PAD_Y,
                    (pop_rc.w - 2.0).max(10.0),
                    (pop_rc.h - DROPDOWN_PAD_Y * 2.0).max(10.0),
                );
                unsafe {
                    ctx.PushAxisAlignedClip(&inner_clip.to_d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                }
                let right_pad = if scrollable { 11.0 } else { 3.0 };
                for (idx, lbl) in labels.iter().enumerate() {
                    let opt_y = pop_rc.y + DROPDOWN_PAD_Y + idx as f32 * dd_item_h - dd_scroll;
                    if opt_y + dd_item_h < inner_clip.y || opt_y > inner_clip.bottom() {
                        continue;
                    }
                    let opt_rc = RectF::new(
                        pop_rc.x + 3.0,
                        opt_y,
                        (pop_rc.w - 3.0 - right_pad).max(10.0),
                        dd_item_h - 2.0,
                    );
                    if st.hovered_dropdown_opt == Some(idx) || idx == sel_idx {
                        unsafe {
                            let bg_col = if st.hovered_dropdown_opt == Some(idx) {
                                p.item_hover
                            } else {
                                p.item_selected
                            };
                            if let Ok(b) = ctx.CreateSolidColorBrush(&bg_col, None) {
                                ctx.FillRoundedRectangle(
                                    &D2D1_ROUNDED_RECT {
                                        rect: opt_rc.to_d2d(),
                                        radiusX: 4.0,
                                        radiusY: 4.0,
                                    },
                                    &b,
                                );
                            }
                        }
                    }
                    let txt_col = if idx == sel_idx && st.hovered_dropdown_opt.is_none() {
                        p.accent_text
                    } else {
                        p.text_primary
                    };
                    draw_text(
                        ctx,
                        lbl,
                        &fmt_body,
                        RectF::new(opt_rc.x + 8.0, opt_rc.y, opt_rc.w - 12.0, opt_rc.h),
                        txt_col,
                    );
                }
                unsafe {
                    ctx.PopAxisAlignedClip();
                }
                if scrollable {
                    draw_thin_scrollbar(
                        ctx,
                        RectF::new(
                            pop_rc.right() - 7.0,
                            pop_rc.y + DROPDOWN_PAD_Y,
                            6.0,
                            inner_clip.h,
                        ),
                        dd_scroll,
                        labels.len() as f32 * dd_item_h,
                        0.85,
                        p,
                    );
                }
            }
        });

        if rendered {
            st.content_height = final_content_h;
            st.hit_items = hits;
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_row_labels(
    ctx: &windows::Win32::Graphics::Direct2D::ID2D1DeviceContext,
    gpu: &SharedGpu,
    p: &ThemePalette,
    x: f32,
    y: f32,
    w: f32,
    row_h: f32,
    title: &str,
) {
    let fmt_body = gpu.fmt_body_sm();
    draw_text(ctx, title, &fmt_body, RectF::new(x, y, w, row_h), p.text_primary);
}

#[allow(clippy::too_many_arguments)]
fn draw_hotkey_row(
    ctx: &windows::Win32::Graphics::Direct2D::ID2D1DeviceContext,
    gpu: &SharedGpu,
    p: &ThemePalette,
    m: &ContentTypography,
    card_x: f32,
    card_w: f32,
    ry: f32,
    title: &str,
    val: &str,
    focused: bool,
    hovered: bool,
) -> RectF {
    let label_w = (card_w * 0.52).round();
    draw_row_labels(ctx, gpu, p, card_x + 12.0, ry, label_w, m.settings_row_h, title);
    let ctrl_x = card_x + 12.0 + label_w + 8.0;
    let ctrl_w = (card_w - (12.0 + label_w + 8.0) - 12.0).max(80.0);
    let rc = RectF::new(
        ctrl_x,
        ry + (m.settings_row_h - m.settings_ctrl_h) * 0.5,
        ctrl_w,
        m.settings_ctrl_h,
    );
    draw_input_frame(ctx, rc, focused, hovered, p);
    let fmt_btn = gpu.fmt_btn();
    draw_text(
        ctx,
        val,
        &fmt_btn,
        rc,
        if focused { p.accent_text } else { p.text_primary },
    );
    rc
}

#[allow(clippy::too_many_arguments)]
fn draw_check_row(
    ctx: &windows::Win32::Graphics::Direct2D::ID2D1DeviceContext,
    gpu: &SharedGpu,
    p: &ThemePalette,
    m: &ContentTypography,
    card_x: f32,
    card_w: f32,
    ry: f32,
    title: &str,
    checked: bool,
    hovered: bool,
) -> RectF {
    draw_row_labels(ctx, gpu, p, card_x + 12.0, ry, card_w - 46.0, m.settings_row_h, title);
    let rc = RectF::new(card_x + card_w - 28.0, ry, 18.0, m.settings_row_h);
    draw_checkbox(ctx, gpu, rc, checked, hovered, p);
    RectF::new(card_x + 8.0, ry, card_w - 16.0, m.settings_row_h)
}

#[allow(clippy::too_many_arguments)]
fn draw_dropdown_row(
    ctx: &windows::Win32::Graphics::Direct2D::ID2D1DeviceContext,
    gpu: &SharedGpu,
    p: &ThemePalette,
    m: &ContentTypography,
    card_x: f32,
    card_w: f32,
    ry: f32,
    title: &str,
    label: &str,
    open: bool,
    hovered: bool,
) -> RectF {
    let label_w = (card_w * 0.52).round();
    draw_row_labels(ctx, gpu, p, card_x + 12.0, ry, label_w, m.settings_row_h, title);
    let ctrl_x = card_x + 12.0 + label_w + 8.0;
    let ctrl_w = (card_w - (12.0 + label_w + 8.0) - 12.0).max(80.0);
    let rc = RectF::new(
        ctrl_x,
        ry + (m.settings_row_h - m.settings_ctrl_h) * 0.5,
        ctrl_w,
        m.settings_ctrl_h,
    );
    draw_input_frame(ctx, rc, open, hovered, p);
    let fmt_body = gpu.fmt_body_sm();
    let fmt_meta = gpu.fmt_meta();
    draw_text(
        ctx,
        label,
        &fmt_body,
        RectF::new(rc.x + 8.0, rc.y, rc.w - 22.0, rc.h),
        p.text_primary,
    );
    draw_text(
        ctx,
        "▾",
        &fmt_meta,
        RectF::new(rc.right() - 16.0, rc.y, 12.0, rc.h),
        p.text_secondary,
    );
    rc
}

fn ensure_class_registered() {
    SETTINGS_REG.with(|flag| {
        if *flag.borrow() {
            return;
        }
        register_window_class(SETTINGS_CLASS, Some(settings_wnd_proc), false);
        *flag.borrow_mut() = true;
    });
}

/// 窗口失焦或非激活时立即释放全局热键捕获，防止用户切窗后锁死全系统键盘。
fn cancel_hotkey_capture_if_active() {
    let was_capturing = SETTINGS_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(st) = guard.as_mut() else {
            return false;
        };
        if st.capturing.is_some() {
            st.capturing = None;
            set_hotkey_capturing(false);
            return true;
        }
        false
    });
    if was_capturing {
        render_settings();
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => paint_window(hwnd, render_settings),
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == WA_INACTIVE as usize {
                cancel_hotkey_capture_if_active();
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            cancel_hotkey_capture_if_active();
            LRESULT(0)
        }
        WM_TIMER => {
            let tid = wparam.0;
            if matches!(
                tid,
                TIMER_RESET_BOUNDS_FEEDBACK
                    | TIMER_RESET_PHRASES_FEEDBACK
                    | TIMER_CLEAR_CLIPBOARD_FEEDBACK
            ) {
                unsafe {
                    let _ = KillTimer(Some(hwnd), tid);
                }
                SETTINGS_STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                    {
                        match tid {
                            TIMER_RESET_BOUNDS_FEEDBACK => st.bounds_reset_feedback = false,
                            TIMER_RESET_PHRASES_FEEDBACK => st.phrases_reset_feedback = false,
                            TIMER_CLEAR_CLIPBOARD_FEEDBACK => st.clipboard_clear_feedback = false,
                            _ => {}
                        }
                    }
                });
                render_settings();
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                let cancelled_sub = SETTINGS_STATE.with(|cell| {
                    let Ok(mut guard) = cell.try_borrow_mut() else {
                        return false;
                    };
                    let Some(st) = guard.as_mut() else {
                        return false;
                    };
                    if st.capturing.is_some() {
                        st.capturing = None;
                        set_hotkey_capturing(false);
                        return true;
                    }
                    if st.open_dropdown.is_some() {
                        st.open_dropdown = None;
                        st.dropdown_scroll = 0.0;
                        st.hovered_dropdown_opt = None;
                        return true;
                    }
                    false
                });
                if cancelled_sub {
                    render_settings();
                } else {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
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
            SETTINGS_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    let m = st.gpu.content_metrics();
                    let dd_item_h = m.settings_dd_item_h;
                    if let Some((kind, anchor)) = st.open_dropdown {
                        let s = st.dpi as f32 / 96.0;
                        let mx = client_pt.x as f32 / s;
                        let my = client_pt.y as f32 / s;
                        let labels = dropdown_labels(kind);
                        let pop = dropdown_popup_rect(anchor, labels.len(), dd_item_h, st.win_h);
                        if pt_ok && pop.contains(mx, my) {
                            let max_dd = dropdown_max_scroll(labels.len(), dd_item_h);
                            if max_dd > 0.0 {
                                let step = (delta / 120.0) * dd_item_h;
                                st.dropdown_scroll = (st.dropdown_scroll - step).clamp(0.0, max_dd);
                                st.hovered_dropdown_opt = dropdown_hit_option(
                                    pop,
                                    labels.len(),
                                    st.dropdown_scroll,
                                    dd_item_h,
                                    mx,
                                    my,
                                );
                            }
                            return;
                        }
                        st.open_dropdown = None;
                        st.dropdown_scroll = 0.0;
                        st.hovered_dropdown_opt = None;
                    }
                    let max_s =
                        (st.content_height - viewport_rect(st.win_w, st.win_h, &m).h).max(0.0);
                    st.scroll_offset = (st.scroll_offset - delta * 0.4).clamp(0.0, max_s);
                }
            });
            render_settings();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            track_mouse_leave(hwnd);
            let changed = SETTINGS_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                let m = st.gpu.content_metrics();
                let dd_item_h = m.settings_dd_item_h;
                let s = st.dpi as f32 / 96.0;
                let mx = (lparam.0 & 0xFFFF) as i16 as f32 / s;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / s;

                let mut new_dd_opt = None;
                if let Some((kind, anchor)) = st.open_dropdown {
                    let labels = dropdown_labels(kind);
                    let pop = dropdown_popup_rect(anchor, labels.len(), dd_item_h, st.win_h);
                    new_dd_opt = dropdown_hit_option(
                        pop,
                        labels.len(),
                        st.dropdown_scroll,
                        dd_item_h,
                        mx,
                        my,
                    );
                }

                let new_close = close_btn_rect(st.win_w).contains(mx, my);
                let new_rst = footer_reset_rect(st.win_w, st.win_h, &m).contains(mx, my);
                let new_save = footer_save_rect(st.win_w, st.win_h, &m).contains(mx, my);
                let new_ctrl = if st.open_dropdown.is_none()
                    && viewport_rect(st.win_w, st.win_h, &m).contains(mx, my)
                {
                    st.hit_items.iter().find(|h| h.rect.contains(mx, my)).map(|h| h.id)
                } else {
                    None
                };

                if new_dd_opt != st.hovered_dropdown_opt
                    || new_close != st.hovered_close
                    || new_rst != st.hovered_reset_def
                    || new_save != st.hovered_save
                    || new_ctrl != st.hovered_control
                {
                    st.hovered_dropdown_opt = new_dd_opt;
                    st.hovered_close = new_close;
                    st.hovered_reset_def = new_rst;
                    st.hovered_save = new_save;
                    st.hovered_control = new_ctrl;
                    true
                } else {
                    false
                }
            });
            if changed {
                render_settings();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            SETTINGS_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(st) = guard.as_mut()
                {
                    st.hovered_control = None;
                    st.hovered_close = false;
                    st.hovered_reset_def = false;
                    st.hovered_save = false;
                    st.hovered_dropdown_opt = None;
                }
            });
            render_settings();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            enum PostAct {
                None,
                Redraw,
                Close,
                Drag,
                Preview(ThemePreviewCallback, String, i32, i32),
                ResetBounds(Rc<dyn Fn()>),
                ResetPhrases(AppPaths),
                ClearClipboard(Rc<dyn Fn()>),
                OpenPhrases(AppPaths),
                SaveAndClose(Rc<dyn Fn(AppSettings)>, AppSettings, bool),
            }
            let act = SETTINGS_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return PostAct::None;
                };
                let Some(st) = guard.as_mut() else {
                    return PostAct::None;
                };
                let m = st.gpu.content_metrics();
                let dd_item_h = m.settings_dd_item_h;
                let s = st.dpi as f32 / 96.0;
                let mx = (lparam.0 & 0xFFFF) as i16 as f32 / s;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / s;

                // 优先处理展开中的下拉浮层
                if let Some((kind, anchor)) = st.open_dropdown {
                    let labels = dropdown_labels(kind);
                    let pop = dropdown_popup_rect(anchor, labels.len(), dd_item_h, st.win_h);
                    let hit_opt = dropdown_hit_option(
                        pop,
                        labels.len(),
                        st.dropdown_scroll,
                        dd_item_h,
                        mx,
                        my,
                    );
                    st.open_dropdown = None;
                    st.dropdown_scroll = 0.0;
                    st.hovered_dropdown_opt = None;
                    if let Some(i) = hit_opt {
                        match kind {
                            DropdownKind::RetentionDays => st.draft.recycle_bin_retention_days = RETENTION_OPTS[i].1,
                            DropdownKind::PasteMaxItems => st.draft.paste_max_items = PASTE_MAX_OPTS[i].1,
                            DropdownKind::ImageDays => st.draft.clipboard_image_retention_days = IMG_DAYS_OPTS[i].1,
                            DropdownKind::ImageMaxMb => st.draft.clipboard_image_max_storage_mb = IMG_MB_OPTS[i].1,
                            DropdownKind::ThemeMode => {
                                st.draft.theme_mode = THEME_OPTS[i].1.to_string();
                                return PostAct::Preview(
                                    Rc::clone(&st.callbacks.on_preview_theme),
                                    st.draft.theme_mode.clone(),
                                    st.draft.window_opacity,
                                    st.draft.content_font_size,
                                );
                            }
                            DropdownKind::Opacity => {
                                st.draft.window_opacity = OPACITY_OPTS[i].1;
                                return PostAct::Preview(
                                    Rc::clone(&st.callbacks.on_preview_theme),
                                    st.draft.theme_mode.clone(),
                                    st.draft.window_opacity,
                                    st.draft.content_font_size,
                                );
                            }
                            DropdownKind::ContentFontSize => {
                                st.draft.content_font_size = FONT_SIZE_OPTS[i].1;
                                return PostAct::Preview(
                                    Rc::clone(&st.callbacks.on_preview_theme),
                                    st.draft.theme_mode.clone(),
                                    st.draft.window_opacity,
                                    st.draft.content_font_size,
                                );
                            }
                        }
                    }
                    return PostAct::Redraw;
                }

                if st.capturing.is_some() {
                    st.capturing = None;
                    set_hotkey_capturing(false);
                }

                if close_btn_rect(st.win_w).contains(mx, my) {
                    return PostAct::Close;
                }
                if footer_reset_rect(st.win_w, st.win_h, &m).contains(mx, my) {
                    st.draft = AppSettings::default();
                    st.auto_start = true;
                    st.error_message = None;
                    return PostAct::Preview(
                        Rc::clone(&st.callbacks.on_preview_theme),
                        st.draft.theme_mode.clone(),
                        st.draft.window_opacity,
                        st.draft.content_font_size,
                    );
                }
                if footer_save_rect(st.win_w, st.win_h, &m).contains(mx, my) {
                    let hk1 = HotkeyDescriptor::parse(&st.draft.hotkey_todo_top_toggle);
                    let hk2 = HotkeyDescriptor::parse(&st.draft.hotkey_clipboard_toggle);
                    match (hk1, hk2) {
                        (Some(a), Some(b))
                            if a.has_valid_modifier_or_function_key()
                                && b.has_valid_modifier_or_function_key() =>
                        {
                            if a.conflicts_with(&b) {
                                st.error_message = Some("两个全局快捷键不能相同".into());
                                return PostAct::Redraw;
                            }
                            if st.draft.todo_is_pass_through {
                                st.draft.todo_is_pinned = true;
                            }
                            st.draft.quick_phrase_trigger_key =
                                normalize_quick_phrase_trigger_key(&st.draft.quick_phrase_trigger_key)
                                    .to_string();
                            st.draft.content_font_size =
                                normalize_content_font_size(st.draft.content_font_size);
                            st.saved = true;
                            return PostAct::SaveAndClose(
                                Rc::clone(&st.callbacks.on_save_settings),
                                st.draft.clone(),
                                st.auto_start,
                            );
                        }
                        _ => {
                            st.error_message = Some("快捷键格式无效，需含修饰键或 F1~F24".into());
                            return PostAct::Redraw;
                        }
                    }
                }

                if viewport_rect(st.win_w, st.win_h, &m).contains(mx, my)
                    && let Some(hit) = st.hit_items.iter().find(|h| h.rect.contains(mx, my))
                {
                    let id = hit.id;
                    let rc = hit.rect;
                    if let Some(kind) = id.dropdown_kind() {
                        let count = dropdown_labels(kind).len();
                        let sel_idx = current_dropdown_selected_index(&st.draft, kind);
                        st.open_dropdown = Some((kind, rc));
                        st.dropdown_scroll = dropdown_initial_scroll(sel_idx, count, dd_item_h);
                        st.hovered_dropdown_opt = None;
                        return PostAct::Redraw;
                    }
                    match id {
                        ControlId::HkTodo => {
                            st.capturing = Some(HotkeyField::Todo);
                            set_hotkey_capturing(true);
                            return PostAct::Redraw;
                        }
                        ControlId::HkClipboard => {
                            st.capturing = Some(HotkeyField::Clipboard);
                            set_hotkey_capturing(true);
                            return PostAct::Redraw;
                        }
                        ControlId::ChkTodoExpand => {
                            st.draft.todo_expanded_display = !st.draft.todo_expanded_display;
                            return PostAct::Redraw;
                        }
                        ControlId::ChkTodoPass => {
                            st.draft.todo_is_pass_through = !st.draft.todo_is_pass_through;
                            if st.draft.todo_is_pass_through {
                                st.draft.todo_is_pinned = true;
                            }
                            return PostAct::Redraw;
                        }
                        ControlId::ChkTrayDbl => {
                            st.draft.tray_double_click_todo_enabled =
                                !st.draft.tray_double_click_todo_enabled;
                            return PostAct::Redraw;
                        }
                        ControlId::BtnResetBounds => {
                            if !st.bounds_reset_feedback {
                                st.bounds_reset_feedback = true;
                                return PostAct::ResetBounds(Rc::clone(&st.callbacks.on_reset_todo_bounds));
                            }
                        }
                        ControlId::ChkQuickPhrase => {
                            st.draft.quick_phrase_enabled = !st.draft.quick_phrase_enabled;
                            return PostAct::Redraw;
                        }
                        ControlId::HkQuickPhraseTrigger => {
                            st.capturing = Some(HotkeyField::QuickPhraseTrigger);
                            set_hotkey_capturing(true);
                            return PostAct::Redraw;
                        }
                        ControlId::BtnEditPhrases => {
                            return PostAct::OpenPhrases(st.paths.clone());
                        }
                        ControlId::BtnResetPhrases => {
                            if !st.phrases_reset_feedback {
                                st.phrases_reset_feedback = true;
                                return PostAct::ResetPhrases(st.paths.clone());
                            }
                        }
                        ControlId::ChkPasteMon => {
                            st.draft.paste_enable_monitoring = !st.draft.paste_enable_monitoring;
                            return PostAct::Redraw;
                        }
                        ControlId::ChkPasteDedup => {
                            st.draft.paste_enable_text_deduplication =
                                !st.draft.paste_enable_text_deduplication;
                            return PostAct::Redraw;
                        }
                        ControlId::ChkPasteMoveTop => {
                            st.draft.paste_move_to_top_on_use =
                                !st.draft.paste_move_to_top_on_use;
                            return PostAct::Redraw;
                        }
                        ControlId::ChkPasteScroll => {
                            st.draft.paste_remember_scroll_position =
                                !st.draft.paste_remember_scroll_position;
                            return PostAct::Redraw;
                        }
                        ControlId::ChkAutoStart => {
                            st.auto_start = !st.auto_start;
                            return PostAct::Redraw;
                        }
                        ControlId::BtnClearClipboard => {
                            if !st.clipboard_clear_feedback {
                                st.clipboard_clear_feedback = true;
                                return PostAct::ClearClipboard(Rc::clone(
                                    &st.callbacks.on_clear_clipboard_unpinned,
                                ));
                            }
                        }
                        ControlId::CmbRetention
                        | ControlId::CmbPasteMax
                        | ControlId::CmbImgDays
                        | ControlId::CmbImgMb
                        | ControlId::CmbTheme
                        | ControlId::CmbOpacity
                        | ControlId::CmbFontSize => {}
                    }
                }

                if my <= TITLE_H {
                    return PostAct::Drag;
                }
                PostAct::None
            });

            match act {
                PostAct::Redraw => render_settings(),
                PostAct::Close => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
                PostAct::Drag => begin_caption_drag_and_clamp(hwnd),
                PostAct::Preview(cb, mode, opacity, font_sz) => {
                    cb(&mode, opacity, font_sz);
                }
                PostAct::ResetBounds(cb) => {
                    unsafe {
                        let _ = SetTimer(Some(hwnd), TIMER_RESET_BOUNDS_FEEDBACK, 1500, None);
                    }
                    cb();
                    render_settings();
                }
                PostAct::ResetPhrases(paths) => {
                    unsafe {
                        let _ = SetTimer(Some(hwnd), TIMER_RESET_PHRASES_FEEDBACK, 1500, None);
                    }
                    reset_default_phrases(&paths);
                    render_settings();
                }
                PostAct::ClearClipboard(cb) => {
                    unsafe {
                        let _ = SetTimer(Some(hwnd), TIMER_CLEAR_CLIPBOARD_FEEDBACK, 1500, None);
                    }
                    cb();
                    render_settings();
                }
                PostAct::OpenPhrases(paths) => {
                    ensure_phrases_file_exists(&paths);
                    let _ = Command::new("notepad.exe").arg(paths.phrases()).spawn();
                }
                PostAct::SaveAndClose(cb, new_settings, auto_start) => {
                    let _ = set_auto_start(auto_start);
                    cb(new_settings);
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                PostAct::None => {}
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let cur_size = SETTINGS_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|st| (st.win_w, st.win_h)))
            });
            if let Some((win_w, win_h)) = cur_size
                && let Some((new_dpi, _, _)) =
                    apply_wm_dpichanged(hwnd, wparam, lparam, Some((win_w, win_h)))
            {
                let scale = new_dpi as f32 / 96.0;
                let w_px = (win_w * scale).round().max(1.0) as u32;
                let h_px = (win_h * scale).round().max(1.0) as u32;
                SETTINGS_STATE.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(st) = guard.as_mut()
                    {
                        st.dpi = new_dpi;
                        if let Some(surf) = st.surface.as_mut() {
                            let _ = surf.ensure_sized(&st.gpu, w_px, h_px, new_dpi, RADIUS_WINDOW);
                        }
                    }
                });
                render_settings();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            set_hotkey_capturing(false);
            set_preferences_window_open(false);
            let rollback = SETTINGS_STATE.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(mut st) = guard.take()
                {
                    if let Some(mut surf) = st.surface.take() {
                        surf.release_buffers(&st.gpu);
                    }
                    if !st.saved {
                        return Some((
                            st.callbacks.on_preview_theme,
                            st.original_settings.theme_mode,
                            st.original_settings.window_opacity,
                            st.original_settings.content_font_size,
                        ));
                    }
                }
                None
            });
            // 未点击保存直接关闭时自动回滚实时预览的主题、不透明度与字体大小
            if let Some((cb, orig_mode, orig_opacity, orig_font_sz)) = rollback {
                cb(&orig_mode, orig_opacity, orig_font_sz);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::gpu::content_typography_for;

    #[test]
    fn dropdown_popup_caps_visible_rows_at_three_and_scrolls_accurately() {
        let std_m = content_typography_for(FONT_SIZE_STANDARD);
        let item_h = std_m.settings_dd_item_h;
        let win_h = std_m.settings_h;
        let anchor = RectF::new(184.0, 200.0, 164.0, std_m.settings_ctrl_h);
        let pop_font = dropdown_popup_rect(anchor, FONT_SIZE_OPTS.len(), item_h, win_h);
        // 4 档字号（小 / 标准 / 大 / 特大）同样严格限高 3 项 = 3*26 + 6 = 84 DIP
        assert_eq!(pop_font.h, 84.0);
        assert_eq!(dropdown_max_scroll(FONT_SIZE_OPTS.len(), item_h), 26.0);

        // 选中默认“标准”（index=1）时 scroll=0；选中末项“特大”（index=3）时滚动至底部
        assert_eq!(dropdown_initial_scroll(1, FONT_SIZE_OPTS.len(), item_h), 0.0);
        let bottom_scroll = dropdown_initial_scroll(3, FONT_SIZE_OPTS.len(), item_h);
        assert_eq!(bottom_scroll, 26.0);
        // 在滚动到底部时，点击第 3 个可见槽位应命中末项“特大”（index=3）
        let hit_last = dropdown_hit_option(
            pop_font,
            FONT_SIZE_OPTS.len(),
            bottom_scroll,
            item_h,
            pop_font.x + 20.0,
            pop_font.y + DROPDOWN_PAD_Y + 2.0 * item_h + 10.0,
        );
        assert_eq!(hit_last, Some(3));

        // 对 6 项透明度下拉同样限高 84 DIP 且最大滚动为 3 * 26
        let pop_op = dropdown_popup_rect(anchor, OPACITY_OPTS.len(), item_h, win_h);
        assert_eq!(pop_op.h, 84.0);
        assert_eq!(dropdown_max_scroll(OPACITY_OPTS.len(), item_h), 3.0 * 26.0);

        // 验证特大字号下窗口尺寸、行高与下拉项高同步放大，左侧标签宽度充裕不截断
        let xl_m = content_typography_for(FONT_SIZE_EXTRA_LARGE);
        assert!(xl_m.settings_w > std_m.settings_w);
        assert!(xl_m.settings_dd_item_h > std_m.settings_dd_item_h);
        let xl_card_w = xl_m.settings_w - H_PAD * 2.0;
        let xl_label_w = (xl_card_w * 0.52).round();
        assert!(xl_label_w >= 200.0);
    }
}
