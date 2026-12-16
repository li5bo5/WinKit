use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Once;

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
    WA_INACTIVE, WM_ACTIVATE, WM_CAPTURECHANGED, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN,
    WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_TIMER,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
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
use crate::ui::tokens::{
    H_PAD, RADIUS_CONTROL, RADIUS_WINDOW, draw_icon_chevron, draw_icon_close,
};
use crate::ui::widgets::{
    RectF, draw_card, draw_card_divider, draw_danger_pill_button, draw_dropdown_frame,
    draw_hairline_separator, draw_icon_btn_bg, draw_input_frame_tinted, draw_pill_button,
    draw_text, draw_thin_scrollbar, draw_toggle_switch, draw_window_shell,
};
use crate::ui::windows::quick_phrase::{open_phrases_file_in_notepad, reset_default_phrases};
use crate::ui::windows::todo_main::set_preferences_window_open;
use crate::ui::windows::window_shell::{
    apply_wm_dpichanged, beep_warning, begin_caption_drag_and_clamp, center_rect_on_primary_px,
    confirm_native_yes_no, lparam_point_dip, lparam_point_px, paint_window, register_window_class,
    release_window_capture, set_window_capture, show_native_warning_box, sync_window_dpi_size,
    track_mouse_leave,
};

const SETTINGS_CLASS: PCWSTR = w!("WinKit_SettingsWindow_v3");
const DROPDOWN_MAX_VISIBLE: usize = 3;
const DROPDOWN_PAD_Y: f32 = 4.0;
const CARD_PAD_X: f32 = 14.0;
const CARD_PAD_Y: f32 = 8.0;
const CARD_GAP_Y: f32 = 14.0;

const TIMER_RESET_BOUNDS_FEEDBACK: usize = 401;
const TIMER_RESET_PHRASES_FEEDBACK: usize = 402;
const TIMER_CLEAR_CLIPBOARD_FEEDBACK: usize = 403;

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

pub type ThemePreviewCallback = Rc<dyn Fn(&str, i32, i32)>;

pub struct SettingsCallbacks {
    pub on_preview_theme: ThemePreviewCallback,
    pub on_save_settings: Rc<dyn Fn(AppSettings)>,
    pub on_reset_todo_bounds: Rc<dyn Fn()>,
    pub on_clear_clipboard_unpinned: Rc<dyn Fn() -> bool>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PressedTarget {
    Close,
    ResetDefault,
    Save,
    Control(ControlId),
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
    pre_pass_pinned: bool,
    original_auto_start: bool,
    auto_start: bool,
    palette: ThemePalette,
    saved: bool,

    scroll_offset: f32,
    capturing: Option<HotkeyField>,
    hotkey_error_field: Option<HotkeyField>,
    open_dropdown: Option<(DropdownKind, RectF)>,
    dropdown_scroll: f32,
    hovered_dropdown_opt: Option<usize>,
    hovered_control: Option<ControlId>,
    hovered_close: bool,
    hovered_reset_def: bool,
    hovered_save: bool,
    pressed: Option<PressedTarget>,
    bounds_reset_feedback: bool,
    phrases_reset_feedback: bool,
    clipboard_clear_feedback: bool,
    error_message: Option<String>,
    hit_items: Vec<HitItem>,
}

static SETTINGS_REG: Once = Once::new();

thread_local! {
    static SETTINGS_STATE: RefCell<Option<SettingsState>> = const { RefCell::new(None) };
}

fn clamped_settings_size(m: &ContentTypography, work_h_dip: f32) -> (f32, f32) {
    let win_w = m.settings_w;
    let win_h = m.settings_h.min((work_h_dip - 24.0).max(400.0));
    (win_w, win_h)
}

fn footer_btn_h(m: &ContentTypography) -> f32 {
    m.settings_ctrl_h + 2.0
}

fn footer_h(m: &ContentTypography) -> f32 {
    footer_btn_h(m) + 26.0
}

fn group_header_step(m: &ContentTypography) -> f32 {
    (m.body_sm_font + 11.0).round()
}

fn right_ctrl_w(card_w: f32) -> f32 {
    (((card_w * 0.39) / 2.0).round() * 2.0).max(96.0)
}

fn content_height(m: &ContentTypography) -> f32 {
    10.0 + 4.0 * group_header_step(m)
        + 22.0 * m.settings_row_h
        + 4.0 * (CARD_PAD_Y * 2.0)
        + 3.0 * CARD_GAP_Y
        + 16.0
}

fn validate_global_hotkey(
    draft: &AppSettings,
    field: HotkeyField,
    desc: &HotkeyDescriptor,
) -> Result<(), &'static str> {
    if !desc.has_valid_modifier_or_function_key() {
        return Err("快捷键需包含修饰键（Ctrl/Alt/Shift/Win）或功能键 F1~F24");
    }
    if is_reserved_system_hotkey(desc) {
        return Err("系统保留编辑组合（Ctrl+C/V/X/Z/A/S）不可设为全局热键");
    }
    let other_raw = match field {
        HotkeyField::Todo => Some(draft.hotkey_clipboard_toggle.as_str()),
        HotkeyField::Clipboard => Some(draft.hotkey_todo_top_toggle.as_str()),
        HotkeyField::QuickPhraseTrigger => None,
    };
    if let Some(other) = other_raw
        && let Some(other_desc) = HotkeyDescriptor::parse(other)
        && desc.conflicts_with(&other_desc)
    {
        return Err("两个全局快捷键不能相同，请更换其他组合");
    }
    Ok(())
}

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

    SETTINGS_REG.call_once(|| {
        register_window_class(SETTINGS_CLASS, Some(settings_wnd_proc), false);
    });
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

    let init_pinned = current_settings.todo_is_pinned;
    let init_auto_start = is_auto_start_enabled();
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
        pre_pass_pinned: init_pinned,
        original_auto_start: init_auto_start,
        auto_start: init_auto_start,
        palette,
        saved: false,
        scroll_offset: 0.0,
        capturing: None,
        hotkey_error_field: None,
        open_dropdown: None,
        dropdown_scroll: 0.0,
        hovered_dropdown_opt: None,
        hovered_control: None,
        hovered_close: false,
        hovered_reset_def: false,
        hovered_save: false,
        pressed: None,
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
        if let Err(msg) = validate_global_hotkey(&st.draft, field, &desc) {
            st.error_message = Some(msg.into());
            st.hotkey_error_field = Some(field);
            return true;
        }
        if let Some(formatted) = desc.format() {
            match field {
                HotkeyField::Todo => st.draft.hotkey_todo_top_toggle = formatted,
                HotkeyField::Clipboard => st.draft.hotkey_clipboard_toggle = formatted,
                HotkeyField::QuickPhraseTrigger => {}
            }
            st.error_message = None;
            st.hotkey_error_field = None;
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
        let mut release_cap = false;
        if (new_w - st.win_w).abs() > 0.5 || (new_h - st.win_h).abs() > 0.5 {
            st.win_w = new_w;
            st.win_h = new_h;
            st.open_dropdown = None;
            st.dropdown_scroll = 0.0;
            st.hovered_dropdown_opt = None;
            st.hovered_control = None;
            st.hovered_close = false;
            st.hovered_reset_def = false;
            st.hovered_save = false;
            release_cap = st.pressed.take().is_some();
            let scale = st.dpi as f32 / 96.0;
            let pw = (new_w * scale).round().max(1.0) as i32;
            let ph = (new_h * scale).round().max(1.0) as i32;
            if let Some(surf) = st.surface.as_mut() {
                let _ = surf.ensure_sized(&st.gpu, pw as u32, ph as u32, st.dpi, RADIUS_WINDOW);
            }
            resize_req = Some((pw, ph, work_px));
        }
        let max_s = (content_height(&m) - viewport_rect(st.win_w, st.win_h, &m).h).max(0.0);
        st.scroll_offset = st.scroll_offset.clamp(0.0, max_s);
        Some((st.hwnd, resize_req, release_cap))
    });
    if let Some((hwnd, resize_req, release_cap)) = info {
        if release_cap {
            release_window_capture();
        }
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

pub fn sync_settings_todo_layer_if_open(pinned: bool, pass_through: bool) {
    let changed = SETTINGS_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(st) = guard.as_mut() else {
            return false;
        };
        if st.draft.todo_is_pinned != pinned || st.draft.todo_is_pass_through != pass_through {
            st.draft.todo_is_pinned = pinned;
            st.draft.todo_is_pass_through = pass_through;
            st.pre_pass_pinned = pinned;
            return true;
        }
        false
    });
    if changed {
        render_settings();
    }
}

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

fn close_btn_rect(win_w: f32, title_h: f32) -> RectF {
    RectF::new(win_w - H_PAD - 26.0, ((title_h - 26.0) * 0.5).round(), 26.0, 26.0)
}

fn footer_btn_w(m: &ContentTypography) -> f32 {
    (88.0 * (m.body_sm_font / 12.0)).round()
}

fn footer_save_rect(win_w: f32, win_h: f32, m: &ContentTypography) -> RectF {
    let fh = footer_h(m);
    let bw = footer_btn_w(m);
    let bh = footer_btn_h(m);
    RectF::new(win_w - H_PAD - bw, win_h - fh + ((fh - bh) * 0.5).round(), bw, bh)
}

fn footer_reset_rect(win_w: f32, win_h: f32, m: &ContentTypography) -> RectF {
    let save_rc = footer_save_rect(win_w, win_h, m);
    let bw = footer_btn_w(m);
    RectF::new(save_rc.x - 10.0 - bw, save_rc.y, bw, save_rc.h)
}

fn viewport_rect(win_w: f32, win_h: f32, m: &ContentTypography) -> RectF {
    let fh = footer_h(m);
    RectF::new(0.0, m.title_bar_h, win_w, (win_h - m.title_bar_h - fh).max(80.0))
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

fn dropdown_popup_rect(
    anchor: RectF,
    count: usize,
    item_h: f32,
    win_h: f32,
    title_h: f32,
) -> RectF {
    let visible_count = count.clamp(1, DROPDOWN_MAX_VISIBLE) as f32;
    let total_h = visible_count * item_h + DROPDOWN_PAD_Y * 2.0;
    let mut top = anchor.bottom() + 3.0;
    if top + total_h > win_h - 8.0 {
        top = (anchor.y - total_h - 3.0).max(title_h + 4.0);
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

        let vp = viewport_rect(win_w, win_h, &m);
        let total_content_h = content_height(&m);
        let max_s = (total_content_h - vp.h).max(0.0);
        st.scroll_offset = st.scroll_offset.clamp(0.0, max_s);
        let scroll = st.scroll_offset;
        let card_x = H_PAD;
        let card_w = win_w - H_PAD * 2.0;
        let ctrl_w = right_ctrl_w(card_w);

        // 仅在本帧渲染成功时替换命中表，防止设备暂不可用时清空旧命中区
        let mut hits: Vec<HitItem> = Vec::with_capacity(24);
        let mut rendered = false;

        let Some(surf) = st.surface.as_mut() else {
            return;
        };
        let gpu = &st.gpu;
        let p = &st.palette;

        let fmt_title = gpu.fmt_title();
        let fmt_bold = gpu.fmt_body_sm_bold();
        let fmt_dd_center = gpu.fmt_body_sm_center();
        let fmt_meta_wrap = gpu.fmt_meta_wrap();

        let _ = surf.render(gpu, |ctx| {
            hits.clear();
            rendered = true;
            draw_window_shell(ctx, win_w, win_h, p, false);

            draw_text(
                ctx,
                "偏好设置",
                &fmt_title,
                RectF::new(H_PAD, 0.0, (win_w - H_PAD * 2.0 - 34.0).max(120.0), m.title_bar_h),
                p.text_primary,
            );
            let close_rc = close_btn_rect(win_w, m.title_bar_h);
            let close_pressed = st.pressed == Some(PressedTarget::Close) && st.hovered_close;
            draw_icon_btn_bg(ctx, close_rc, st.hovered_close, close_pressed, true, p);
            draw_icon_close(
                ctx,
                &gpu.round_stroke,
                close_rc.cx(),
                close_rc.cy() + if close_pressed { 0.5 } else { 0.0 },
                4.2,
                if st.hovered_close {
                    p.text_on_danger
                } else {
                    p.text_secondary
                },
            );
            draw_hairline_separator(ctx, m.title_bar_h - 1.0, win_w, p);

            let div_l = card_x + CARD_PAD_X;
            let div_r = card_x + card_w - CARD_PAD_X;
            let is_ctrl_pressed = |id: ControlId| {
                st.pressed == Some(PressedTarget::Control(id)) && st.hovered_control == Some(id)
            };

            unsafe {
                ctx.PushAxisAlignedClip(&vp.to_d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }

            let mut y = vp.y + 10.0 - scroll;

            draw_text(ctx, "待办清单", &fmt_bold, RectF::new(card_x + 2.0, y, card_w, grp_label_h), p.text_secondary);
            y += grp_step;
            let card1_h = 6.0 * row_h + CARD_PAD_Y * 2.0;
            draw_card(ctx, RectF::new(card_x, y, card_w, card1_h), p);
            let mut ry = y + CARD_PAD_Y;

            let hk1_rc = draw_hotkey_row(
                ctx, gpu, p, &m, card_x, card_w, ctrl_w, ry,
                "唤出/隐藏待办清单快捷键",
                if st.capturing == Some(HotkeyField::Todo) { "请按下快捷键..." } else { &st.draft.hotkey_todo_top_toggle },
                st.capturing == Some(HotkeyField::Todo),
                st.hovered_control == Some(ControlId::HkTodo),
                st.hotkey_error_field == Some(HotkeyField::Todo),
                false,
            );
            hits.push(HitItem { id: ControlId::HkTodo, rect: hk1_rc });
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let c1 = draw_check_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "待办内容展开显示",
                st.draft.todo_expanded_display,
                st.hovered_control == Some(ControlId::ChkTodoExpand),
                is_ctrl_pressed(ControlId::ChkTodoExpand),
                false,
            );
            hits.push(HitItem { id: ControlId::ChkTodoExpand, rect: c1 });
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let c2 = draw_check_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "穿透模式",
                st.draft.todo_is_pass_through,
                st.hovered_control == Some(ControlId::ChkTodoPass),
                is_ctrl_pressed(ControlId::ChkTodoPass),
                false,
            );
            hits.push(HitItem { id: ControlId::ChkTodoPass, rect: c2 });
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let c3 = draw_check_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "双击托盘唤出待办清单",
                st.draft.tray_double_click_todo_enabled,
                st.hovered_control == Some(ControlId::ChkTrayDbl),
                is_ctrl_pressed(ControlId::ChkTrayDbl),
                false,
            );
            hits.push(HitItem { id: ControlId::ChkTrayDbl, rect: c3 });
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let d1 = draw_dropdown_row(
                ctx, gpu, p, &m, card_x, card_w, ctrl_w, ry,
                "历史记录保留天数",
                label_for_i32(RETENTION_OPTS, st.draft.recycle_bin_retention_days),
                st.open_dropdown.is_some_and(|(k, _)| k == DropdownKind::RetentionDays),
                st.hovered_control == Some(ControlId::CmbRetention),
                is_ctrl_pressed(ControlId::CmbRetention),
                false,
            );
            hits.push(HitItem { id: ControlId::CmbRetention, rect: d1 });
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let rb_rc = RectF::new(
                card_x + card_w - CARD_PAD_X - ctrl_w,
                ry + ((row_h - ctrl_h) * 0.5).round(),
                ctrl_w,
                ctrl_h,
            );
            draw_row_labels(
                ctx,
                gpu,
                p,
                card_x + CARD_PAD_X,
                ry,
                (rb_rc.x - (card_x + CARD_PAD_X) - 8.0).max(80.0),
                row_h,
                "重置待办窗口布局",
                false,
            );
            draw_pill_button(
                ctx, gpu, rb_rc,
                if st.bounds_reset_feedback { "已重置" } else { "重置布局" },
                false,
                st.hovered_control == Some(ControlId::BtnResetBounds),
                is_ctrl_pressed(ControlId::BtnResetBounds),
                st.bounds_reset_feedback,
                p,
            );
            hits.push(HitItem { id: ControlId::BtnResetBounds, rect: rb_rc });
            y += card1_h + CARD_GAP_Y;

            draw_text(ctx, "常用短语", &fmt_bold, RectF::new(card_x + 2.0, y, card_w, grp_label_h), p.text_secondary);
            y += grp_step;
            let card2_h = 3.0 * row_h + CARD_PAD_Y * 2.0;
            draw_card(ctx, RectF::new(card_x, y, card_w, card2_h), p);
            ry = y + CARD_PAD_Y;
            let qp_pair = format_quick_phrase_trigger_pair(&st.draft.quick_phrase_trigger_key);
            let qp_title = format!("启用连续输入 {qp_pair} 呼出短语");
            let c4 = draw_check_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                &qp_title,
                st.draft.quick_phrase_enabled,
                st.hovered_control == Some(ControlId::ChkQuickPhrase),
                is_ctrl_pressed(ControlId::ChkQuickPhrase),
                false,
            );
            hits.push(HitItem { id: ControlId::ChkQuickPhrase, rect: c4 });
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let qp_sub_disabled = !st.draft.quick_phrase_enabled;
            let hk_qp_rc = draw_hotkey_row(
                ctx, gpu, p, &m, card_x, card_w, ctrl_w, ry,
                "连击触发字符",
                if st.capturing == Some(HotkeyField::QuickPhraseTrigger) {
                    "请按单个字符..."
                } else {
                    &qp_pair
                },
                st.capturing == Some(HotkeyField::QuickPhraseTrigger),
                st.hovered_control == Some(ControlId::HkQuickPhraseTrigger),
                st.hotkey_error_field == Some(HotkeyField::QuickPhraseTrigger),
                qp_sub_disabled,
            );
            if !qp_sub_disabled {
                hits.push(HitItem { id: ControlId::HkQuickPhraseTrigger, rect: hk_qp_rc });
            }
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let pair_gap = 6.0;
            let small_btn_w = (ctrl_w - pair_gap) * 0.5;
            let btn_y = ry + ((row_h - ctrl_h) * 0.5).round();
            let rp_rc = RectF::new(card_x + card_w - CARD_PAD_X - small_btn_w, btn_y, small_btn_w, ctrl_h);
            let ep_rc = RectF::new(rp_rc.x - pair_gap - small_btn_w, btn_y, small_btn_w, ctrl_h);
            draw_row_labels(
                ctx,
                gpu,
                p,
                card_x + CARD_PAD_X,
                ry,
                (ep_rc.x - (card_x + CARD_PAD_X) - 8.0).max(80.0),
                row_h,
                "短语库管理",
                false,
            );
            draw_pill_button(
                ctx, gpu, ep_rc, "编辑", false,
                st.hovered_control == Some(ControlId::BtnEditPhrases),
                is_ctrl_pressed(ControlId::BtnEditPhrases),
                false, p,
            );
            draw_pill_button(
                ctx, gpu, rp_rc,
                if st.phrases_reset_feedback { "已重置" } else { "重置" },
                false,
                st.hovered_control == Some(ControlId::BtnResetPhrases),
                is_ctrl_pressed(ControlId::BtnResetPhrases),
                st.phrases_reset_feedback,
                p,
            );
            hits.push(HitItem { id: ControlId::BtnEditPhrases, rect: ep_rc });
            hits.push(HitItem { id: ControlId::BtnResetPhrases, rect: rp_rc });
            y += card2_h + CARD_GAP_Y;

            draw_text(ctx, "剪贴板", &fmt_bold, RectF::new(card_x + 2.0, y, card_w, grp_label_h), p.text_secondary);
            y += grp_step;
            let card3_h = 9.0 * row_h + CARD_PAD_Y * 2.0;
            draw_card(ctx, RectF::new(card_x, y, card_w, card3_h), p);
            ry = y + CARD_PAD_Y;
            let clip_sub_disabled = !st.draft.paste_enable_monitoring;
            let hk2_rc = draw_hotkey_row(
                ctx, gpu, p, &m, card_x, card_w, ctrl_w, ry,
                "唤出剪贴板快捷键",
                if st.capturing == Some(HotkeyField::Clipboard) { "请按下快捷键..." } else { &st.draft.hotkey_clipboard_toggle },
                st.capturing == Some(HotkeyField::Clipboard),
                st.hovered_control == Some(ControlId::HkClipboard),
                st.hotkey_error_field == Some(HotkeyField::Clipboard),
                clip_sub_disabled,
            );
            if !clip_sub_disabled {
                hits.push(HitItem { id: ControlId::HkClipboard, rect: hk2_rc });
            }
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let c5 = draw_check_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "启用剪贴板监听与记录",
                st.draft.paste_enable_monitoring,
                st.hovered_control == Some(ControlId::ChkPasteMon),
                is_ctrl_pressed(ControlId::ChkPasteMon),
                false,
            );
            hits.push(HitItem { id: ControlId::ChkPasteMon, rect: c5 });
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let c6 = draw_check_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "启用历史文本自动去重",
                st.draft.paste_enable_text_deduplication,
                st.hovered_control == Some(ControlId::ChkPasteDedup),
                is_ctrl_pressed(ControlId::ChkPasteDedup),
                clip_sub_disabled,
            );
            if !clip_sub_disabled {
                hits.push(HitItem { id: ControlId::ChkPasteDedup, rect: c6 });
            }
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let c_move_top = draw_check_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "粘贴文本后自动移至顶部",
                st.draft.paste_move_to_top_on_use,
                st.hovered_control == Some(ControlId::ChkPasteMoveTop),
                is_ctrl_pressed(ControlId::ChkPasteMoveTop),
                clip_sub_disabled,
            );
            if !clip_sub_disabled {
                hits.push(HitItem { id: ControlId::ChkPasteMoveTop, rect: c_move_top });
            }
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let c7 = draw_check_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "记忆剪贴板列表滚动位置",
                st.draft.paste_remember_scroll_position,
                st.hovered_control == Some(ControlId::ChkPasteScroll),
                is_ctrl_pressed(ControlId::ChkPasteScroll),
                clip_sub_disabled,
            );
            if !clip_sub_disabled {
                hits.push(HitItem { id: ControlId::ChkPasteScroll, rect: c7 });
            }
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let d2 = draw_dropdown_row(
                ctx, gpu, p, &m, card_x, card_w, ctrl_w, ry,
                "文本记录保留条数",
                label_for_i32(PASTE_MAX_OPTS, st.draft.paste_max_items),
                st.open_dropdown.is_some_and(|(k, _)| k == DropdownKind::PasteMaxItems),
                st.hovered_control == Some(ControlId::CmbPasteMax),
                is_ctrl_pressed(ControlId::CmbPasteMax),
                clip_sub_disabled,
            );
            if !clip_sub_disabled {
                hits.push(HitItem { id: ControlId::CmbPasteMax, rect: d2 });
            }
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let d3 = draw_dropdown_row(
                ctx, gpu, p, &m, card_x, card_w, ctrl_w, ry,
                "图片历史保留天数",
                label_for_i32(IMG_DAYS_OPTS, st.draft.clipboard_image_retention_days),
                st.open_dropdown.is_some_and(|(k, _)| k == DropdownKind::ImageDays),
                st.hovered_control == Some(ControlId::CmbImgDays),
                is_ctrl_pressed(ControlId::CmbImgDays),
                clip_sub_disabled,
            );
            if !clip_sub_disabled {
                hits.push(HitItem { id: ControlId::CmbImgDays, rect: d3 });
            }
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let d4 = draw_dropdown_row(
                ctx, gpu, p, &m, card_x, card_w, ctrl_w, ry,
                "图片最大存储空间",
                label_for_i32(IMG_MB_OPTS, st.draft.clipboard_image_max_storage_mb),
                st.open_dropdown.is_some_and(|(k, _)| k == DropdownKind::ImageMaxMb),
                st.hovered_control == Some(ControlId::CmbImgMb),
                is_ctrl_pressed(ControlId::CmbImgMb),
                clip_sub_disabled,
            );
            if !clip_sub_disabled {
                hits.push(HitItem { id: ControlId::CmbImgMb, rect: d4 });
            }
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let cc_rc = RectF::new(
                card_x + card_w - CARD_PAD_X - ctrl_w,
                ry + ((row_h - ctrl_h) * 0.5).round(),
                ctrl_w,
                ctrl_h,
            );
            draw_row_labels(
                ctx,
                gpu,
                p,
                card_x + CARD_PAD_X,
                ry,
                (cc_rc.x - (card_x + CARD_PAD_X) - 8.0).max(80.0),
                row_h,
                "清空剪贴板历史",
                false,
            );
            draw_danger_pill_button(
                ctx,
                gpu,
                cc_rc,
                if st.clipboard_clear_feedback { "已清空" } else { "清空历史" },
                st.hovered_control == Some(ControlId::BtnClearClipboard),
                is_ctrl_pressed(ControlId::BtnClearClipboard),
                st.clipboard_clear_feedback,
                p,
            );
            hits.push(HitItem { id: ControlId::BtnClearClipboard, rect: cc_rc });
            y += card3_h + CARD_GAP_Y;

            draw_text(ctx, "常规与外观", &fmt_bold, RectF::new(card_x + 2.0, y, card_w, grp_label_h), p.text_secondary);
            y += grp_step;
            let card4_h = 4.0 * row_h + CARD_PAD_Y * 2.0;
            draw_card(ctx, RectF::new(card_x, y, card_w, card4_h), p);
            ry = y + CARD_PAD_Y;
            let d5 = draw_dropdown_row(
                ctx, gpu, p, &m, card_x, card_w, ctrl_w, ry,
                "颜色主题",
                label_for_str(THEME_OPTS, &st.draft.theme_mode),
                st.open_dropdown.is_some_and(|(k, _)| k == DropdownKind::ThemeMode),
                st.hovered_control == Some(ControlId::CmbTheme),
                is_ctrl_pressed(ControlId::CmbTheme),
                false,
            );
            hits.push(HitItem { id: ControlId::CmbTheme, rect: d5 });
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let d6 = draw_dropdown_row(
                ctx, gpu, p, &m, card_x, card_w, ctrl_w, ry,
                "窗口不透明度",
                label_for_i32(OPACITY_OPTS, st.draft.window_opacity),
                st.open_dropdown.is_some_and(|(k, _)| k == DropdownKind::Opacity),
                st.hovered_control == Some(ControlId::CmbOpacity),
                is_ctrl_pressed(ControlId::CmbOpacity),
                false,
            );
            hits.push(HitItem { id: ControlId::CmbOpacity, rect: d6 });
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let d7 = draw_dropdown_row(
                ctx, gpu, p, &m, card_x, card_w, ctrl_w, ry,
                "字体大小",
                label_for_i32(FONT_SIZE_OPTS, normalize_content_font_size(st.draft.content_font_size)),
                st.open_dropdown.is_some_and(|(k, _)| k == DropdownKind::ContentFontSize),
                st.hovered_control == Some(ControlId::CmbFontSize),
                is_ctrl_pressed(ControlId::CmbFontSize),
                false,
            );
            hits.push(HitItem { id: ControlId::CmbFontSize, rect: d7 });
            ry += row_h;
            draw_card_divider(ctx, ry, div_l, div_r, p);
            let c8 = draw_check_row(
                ctx, gpu, p, &m, card_x, card_w, ry,
                "开机时自动启动 WinKit",
                st.auto_start,
                st.hovered_control == Some(ControlId::ChkAutoStart),
                is_ctrl_pressed(ControlId::ChkAutoStart),
                false,
            );
            hits.push(HitItem { id: ControlId::ChkAutoStart, rect: c8 });

            unsafe {
                ctx.PopAxisAlignedClip();
            }

            draw_thin_scrollbar(
                ctx,
                RectF::new(win_w - 8.0, vp.y, 7.0, vp.h),
                st.scroll_offset,
                total_content_h,
                0.8,
                p,
            );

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
            let rst_pressed = st.pressed == Some(PressedTarget::ResetDefault) && st.hovered_reset_def;
            let save_pressed = st.pressed == Some(PressedTarget::Save) && st.hovered_save;
            draw_pill_button(
                ctx, gpu, reset_rc, "恢复默认", false, st.hovered_reset_def, rst_pressed, false, p,
            );
            draw_pill_button(
                ctx, gpu, save_rc, "保存", true, st.hovered_save, save_pressed, false, p,
            );

            if let Some((kind, anchor)) = st.open_dropdown {
                let labels = dropdown_labels(kind);
                let pop_rc = dropdown_popup_rect(anchor, labels.len(), dd_item_h, win_h, m.title_bar_h);
                let scrollable = labels.len() > DROPDOWN_MAX_VISIBLE;
                let max_dd_scroll = dropdown_max_scroll(labels.len(), dd_item_h);
                let dd_scroll = st.dropdown_scroll.clamp(0.0, max_dd_scroll);
                let sel_idx = current_dropdown_selected_index(&st.draft, kind);
                unsafe {
                    let fill_rr = D2D1_ROUNDED_RECT {
                        rect: pop_rc.to_d2d(),
                        radiusX: RADIUS_CONTROL,
                        radiusY: RADIUS_CONTROL,
                    };
                    if let Ok(b) = ctx.CreateSolidColorBrush(&p.dropdown_bg, None) {
                        ctx.FillRoundedRectangle(&fill_rr, &b);
                    }
                    let stroke_rr = D2D1_ROUNDED_RECT {
                        rect: pop_rc.inset(0.5, 0.5).to_d2d(),
                        radiusX: (RADIUS_CONTROL - 0.5).max(1.0),
                        radiusY: (RADIUS_CONTROL - 0.5).max(1.0),
                    };
                    if let Ok(b) = ctx.CreateSolidColorBrush(&p.window_border, None) {
                        ctx.DrawRoundedRectangle(&stroke_rr, &b, 1.0, None);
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
                let right_pad = if scrollable { 11.0 } else { 4.0 };
                for (idx, lbl) in labels.iter().enumerate() {
                    let opt_y = pop_rc.y + DROPDOWN_PAD_Y + idx as f32 * dd_item_h - dd_scroll;
                    if opt_y + dd_item_h < inner_clip.y || opt_y > inner_clip.bottom() {
                        continue;
                    }
                    let opt_rc = RectF::new(
                        pop_rc.x + 4.0,
                        opt_y + 1.0,
                        (pop_rc.w - 4.0 - right_pad).max(10.0),
                        (dd_item_h - 2.0).max(10.0),
                    );
                    let is_hov = st.hovered_dropdown_opt == Some(idx);
                    let is_sel = idx == sel_idx;
                    if is_hov || is_sel {
                        unsafe {
                            let bg_col = if is_hov {
                                p.item_hover
                            } else {
                                p.item_selected
                            };
                            if let Ok(b) = ctx.CreateSolidColorBrush(&bg_col, None) {
                                ctx.FillRoundedRectangle(
                                    &D2D1_ROUNDED_RECT {
                                        rect: opt_rc.to_d2d(),
                                        radiusX: 4.5,
                                        radiusY: 4.5,
                                    },
                                    &b,
                                );
                            }
                        }
                    }
                    let txt_col = if is_sel && st.hovered_dropdown_opt.is_none() {
                        p.accent_text
                    } else {
                        p.text_primary
                    };
                    draw_text(
                        ctx,
                        lbl,
                        &fmt_dd_center,
                        RectF::new(pop_rc.x + 11.0, opt_rc.y, (pop_rc.w - 22.0).max(10.0), opt_rc.h),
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
            st.hit_items = hits;
        }
    });
}

fn is_control_disabled(draft: &AppSettings, id: ControlId) -> bool {
    match id {
        ControlId::HkQuickPhraseTrigger => !draft.quick_phrase_enabled,
        ControlId::HkClipboard
        | ControlId::ChkPasteDedup
        | ControlId::ChkPasteMoveTop
        | ControlId::ChkPasteScroll
        | ControlId::CmbPasteMax
        | ControlId::CmbImgDays
        | ControlId::CmbImgMb => !draft.paste_enable_monitoring,
        _ => false,
    }
}

fn is_reserved_system_hotkey(desc: &HotkeyDescriptor) -> bool {
    desc.ctrl
        && !desc.alt
        && !desc.shift
        && !desc.win
        && matches!(desc.vk_code, 0x43 | 0x56 | 0x58 | 0x5A | 0x41 | 0x53)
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
    disabled: bool,
) {
    let fmt_body = gpu.fmt_body_sm();
    let col = if disabled {
        p.text_tertiary
    } else {
        p.text_primary
    };
    draw_text(ctx, title, &fmt_body, RectF::new(x, y, w, row_h), col);
}

#[allow(clippy::too_many_arguments)]
fn draw_hotkey_row(
    ctx: &windows::Win32::Graphics::Direct2D::ID2D1DeviceContext,
    gpu: &SharedGpu,
    p: &ThemePalette,
    m: &ContentTypography,
    card_x: f32,
    card_w: f32,
    ctrl_w: f32,
    ry: f32,
    title: &str,
    val: &str,
    focused: bool,
    hovered: bool,
    has_error: bool,
    disabled: bool,
) -> RectF {
    let ctrl_x = card_x + card_w - CARD_PAD_X - ctrl_w;
    let label_w = (ctrl_x - (card_x + CARD_PAD_X) - 8.0).max(80.0);
    draw_row_labels(
        ctx,
        gpu,
        p,
        card_x + CARD_PAD_X,
        ry,
        label_w,
        m.settings_row_h,
        title,
        disabled,
    );
    let rc = RectF::new(
        ctrl_x,
        ry + ((m.settings_row_h - m.settings_ctrl_h) * 0.5).round(),
        ctrl_w,
        m.settings_ctrl_h,
    );
    let eff_focused = focused && !disabled;
    let eff_hovered = hovered && !disabled;
    draw_input_frame_tinted(ctx, rc, eff_focused, eff_hovered, true, p);
    let fmt_btn = gpu.fmt_btn();
    let val_col = if disabled {
        p.text_tertiary
    } else if has_error {
        p.error_text
    } else if eff_focused {
        p.accent_text
    } else {
        p.text_primary
    };
    draw_text(ctx, val, &fmt_btn, rc, val_col);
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
    pressed: bool,
    disabled: bool,
) -> RectF {
    let hit_rc = RectF::new(card_x + 6.0, ry + 1.0, card_w - 12.0, m.settings_row_h - 2.0);
    let eff_hovered = hovered && !disabled;
    let eff_pressed = pressed && !disabled;
    if eff_hovered {
        let mut subtle = if eff_pressed {
            p.item_pressed
        } else {
            p.item_hover
        };
        if !eff_pressed {
            subtle.a *= 0.72;
        }
        unsafe {
            if let Ok(b) = ctx.CreateSolidColorBrush(&subtle, None) {
                ctx.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: hit_rc.to_d2d(),
                        radiusX: RADIUS_CONTROL,
                        radiusY: RADIUS_CONTROL,
                    },
                    &b,
                );
            }
        }
    }
    let label_w = (card_w - CARD_PAD_X * 2.0 - 44.0).max(80.0);
    draw_row_labels(
        ctx,
        gpu,
        p,
        card_x + CARD_PAD_X,
        ry,
        label_w,
        m.settings_row_h,
        title,
        disabled,
    );
    let rc = RectF::new(card_x + card_w - CARD_PAD_X - 36.0, ry, 36.0, m.settings_row_h);
    draw_toggle_switch(ctx, rc, checked && !disabled, eff_hovered, eff_pressed, p);
    hit_rc
}

#[allow(clippy::too_many_arguments)]
fn draw_dropdown_row(
    ctx: &windows::Win32::Graphics::Direct2D::ID2D1DeviceContext,
    gpu: &SharedGpu,
    p: &ThemePalette,
    m: &ContentTypography,
    card_x: f32,
    card_w: f32,
    ctrl_w: f32,
    ry: f32,
    title: &str,
    label: &str,
    open: bool,
    hovered: bool,
    pressed: bool,
    disabled: bool,
) -> RectF {
    let ctrl_x = card_x + card_w - CARD_PAD_X - ctrl_w;
    let label_w = (ctrl_x - (card_x + CARD_PAD_X) - 8.0).max(80.0);
    draw_row_labels(
        ctx,
        gpu,
        p,
        card_x + CARD_PAD_X,
        ry,
        label_w,
        m.settings_row_h,
        title,
        disabled,
    );
    let rc = RectF::new(
        ctrl_x,
        ry + ((m.settings_row_h - m.settings_ctrl_h) * 0.5).round(),
        ctrl_w,
        m.settings_ctrl_h,
    );
    let eff_open = open && !disabled;
    let eff_hovered = hovered && !disabled;
    let eff_pressed = pressed && !disabled;
    draw_dropdown_frame(ctx, rc, eff_open, eff_hovered, eff_pressed, p);
    let fmt_center = gpu.fmt_body_sm_center();
    let dy = if eff_pressed { 0.5 } else { 0.0 };
    draw_text(
        ctx,
        label,
        &fmt_center,
        RectF::new(rc.x + 18.0, rc.y + dy, (rc.w - 36.0).max(16.0), rc.h),
        if disabled {
            p.text_tertiary
        } else {
            p.text_primary
        },
    );
    draw_icon_chevron(
        ctx,
        &gpu.round_stroke,
        rc.right() - 12.0,
        rc.cy() + dy,
        eff_open,
        if disabled {
            p.text_tertiary
        } else if eff_open {
            p.accent_text
        } else if eff_hovered {
            p.text_primary
        } else {
            p.text_secondary
        },
    );
    rc
}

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
            let (sx, sy) = lparam_point_px(lparam);
            let mut client_pt = POINT { x: sx, y: sy };
            let pt_ok = unsafe { ScreenToClient(hwnd, &mut client_pt).as_bool() };
            let release_cap = SETTINGS_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                let m = st.gpu.content_metrics();
                let dd_item_h = m.settings_dd_item_h;
                let s = st.dpi as f32 / 96.0;
                let mx = client_pt.x as f32 / s;
                let my = client_pt.y as f32 / s;
                if let Some((kind, anchor)) = st.open_dropdown {
                    let labels = dropdown_labels(kind);
                    let pop = dropdown_popup_rect(
                        anchor,
                        labels.len(),
                        dd_item_h,
                        st.win_h,
                        m.title_bar_h,
                    );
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
                        return false;
                    }
                    st.open_dropdown = None;
                    st.dropdown_scroll = 0.0;
                    st.hovered_dropdown_opt = None;
                }
                let vp = viewport_rect(st.win_w, st.win_h, &m);
                let max_s = (content_height(&m) - vp.h).max(0.0);
                let old_scroll = st.scroll_offset;
                st.scroll_offset = (st.scroll_offset - delta * 0.4).clamp(0.0, max_s);
                let dy = old_scroll - st.scroll_offset;
                if dy.abs() > 0.001 {
                    for h in &mut st.hit_items {
                        h.rect.y += dy;
                    }
                }
                if pt_ok {
                    st.hovered_control = if vp.contains(mx, my) {
                        st.hit_items.iter().find(|h| h.rect.contains(mx, my)).map(|h| h.id)
                    } else {
                        None
                    };
                }
                matches!(st.pressed, Some(PressedTarget::Control(_))) && st.pressed.take().is_some()
            });
            if release_cap {
                release_window_capture();
            }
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
                let (mx, my) = lparam_point_dip(lparam, st.dpi);

                let mut new_dd_opt = None;
                if let Some((kind, anchor)) = st.open_dropdown {
                    let labels = dropdown_labels(kind);
                    let pop = dropdown_popup_rect(anchor, labels.len(), dd_item_h, st.win_h, m.title_bar_h);
                    new_dd_opt = dropdown_hit_option(
                        pop,
                        labels.len(),
                        st.dropdown_scroll,
                        dd_item_h,
                        mx,
                        my,
                    );
                }

                let new_close = close_btn_rect(st.win_w, m.title_bar_h).contains(mx, my);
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
            enum DownAct {
                None,
                Redraw,
                CapturePressed,
                Drag,
                Preview(ThemePreviewCallback, String, i32, i32),
            }
            let act = SETTINGS_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return DownAct::None;
                };
                let Some(st) = guard.as_mut() else {
                    return DownAct::None;
                };
                let m = st.gpu.content_metrics();
                let dd_item_h = m.settings_dd_item_h;
                let (mx, my) = lparam_point_dip(lparam, st.dpi);

                if let Some((kind, anchor)) = st.open_dropdown {
                    let labels = dropdown_labels(kind);
                    let pop = dropdown_popup_rect(anchor, labels.len(), dd_item_h, st.win_h, m.title_bar_h);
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
                    st.pressed = None;
                    st.hovered_close = close_btn_rect(st.win_w, m.title_bar_h).contains(mx, my);
                    st.hovered_reset_def = footer_reset_rect(st.win_w, st.win_h, &m).contains(mx, my);
                    st.hovered_save = footer_save_rect(st.win_w, st.win_h, &m).contains(mx, my);
                    st.hovered_control = if viewport_rect(st.win_w, st.win_h, &m).contains(mx, my) {
                        st.hit_items.iter().find(|h| h.rect.contains(mx, my)).map(|h| h.id)
                    } else {
                        None
                    };
                    if let Some(i) = hit_opt {
                        match kind {
                            DropdownKind::RetentionDays => st.draft.recycle_bin_retention_days = RETENTION_OPTS[i].1,
                            DropdownKind::PasteMaxItems => st.draft.paste_max_items = PASTE_MAX_OPTS[i].1,
                            DropdownKind::ImageDays => st.draft.clipboard_image_retention_days = IMG_DAYS_OPTS[i].1,
                            DropdownKind::ImageMaxMb => st.draft.clipboard_image_max_storage_mb = IMG_MB_OPTS[i].1,
                            DropdownKind::ThemeMode => {
                                st.draft.theme_mode = THEME_OPTS[i].1.to_string();
                                return DownAct::Preview(
                                    Rc::clone(&st.callbacks.on_preview_theme),
                                    st.draft.theme_mode.clone(),
                                    st.draft.window_opacity,
                                    st.draft.content_font_size,
                                );
                            }
                            DropdownKind::Opacity => {
                                st.draft.window_opacity = OPACITY_OPTS[i].1;
                                return DownAct::Preview(
                                    Rc::clone(&st.callbacks.on_preview_theme),
                                    st.draft.theme_mode.clone(),
                                    st.draft.window_opacity,
                                    st.draft.content_font_size,
                                );
                            }
                            DropdownKind::ContentFontSize => {
                                st.draft.content_font_size = FONT_SIZE_OPTS[i].1;
                                return DownAct::Preview(
                                    Rc::clone(&st.callbacks.on_preview_theme),
                                    st.draft.theme_mode.clone(),
                                    st.draft.window_opacity,
                                    st.draft.content_font_size,
                                );
                            }
                        }
                    }
                    return DownAct::Redraw;
                }

                let mut cancelled_capture = false;
                if st.capturing.is_some() {
                    st.capturing = None;
                    set_hotkey_capturing(false);
                    cancelled_capture = true;
                }

                if close_btn_rect(st.win_w, m.title_bar_h).contains(mx, my) {
                    st.hovered_close = true;
                    st.pressed = Some(PressedTarget::Close);
                    return DownAct::CapturePressed;
                }
                if footer_reset_rect(st.win_w, st.win_h, &m).contains(mx, my) {
                    st.hovered_reset_def = true;
                    st.pressed = Some(PressedTarget::ResetDefault);
                    return DownAct::CapturePressed;
                }
                if footer_save_rect(st.win_w, st.win_h, &m).contains(mx, my) {
                    st.hovered_save = true;
                    st.pressed = Some(PressedTarget::Save);
                    return DownAct::CapturePressed;
                }

                if viewport_rect(st.win_w, st.win_h, &m).contains(mx, my)
                    && let Some(hit) = st.hit_items.iter().find(|h| h.rect.contains(mx, my))
                {
                    let id = hit.id;
                    if is_control_disabled(&st.draft, id) {
                        return if cancelled_capture {
                            DownAct::Redraw
                        } else {
                            DownAct::None
                        };
                    }
                    let hk_field = match id {
                        ControlId::HkTodo => Some(HotkeyField::Todo),
                        ControlId::HkClipboard => Some(HotkeyField::Clipboard),
                        ControlId::HkQuickPhraseTrigger => Some(HotkeyField::QuickPhraseTrigger),
                        _ => None,
                    };
                    if let Some(field) = hk_field {
                        st.hovered_control = Some(id);
                        st.capturing = Some(field);
                        st.hotkey_error_field = None;
                        st.error_message = None;
                        set_hotkey_capturing(true);
                        return DownAct::Redraw;
                    }
                    let is_disabled = (id == ControlId::BtnResetBounds && st.bounds_reset_feedback)
                        || (id == ControlId::BtnResetPhrases && st.phrases_reset_feedback)
                        || (id == ControlId::BtnClearClipboard && st.clipboard_clear_feedback);
                    if !is_disabled {
                        st.hovered_control = Some(id);
                        st.pressed = Some(PressedTarget::Control(id));
                        return DownAct::CapturePressed;
                    }
                }

                if my <= m.title_bar_h {
                    return DownAct::Drag;
                }
                if cancelled_capture {
                    DownAct::Redraw
                } else {
                    DownAct::None
                }
            });

            match act {
                DownAct::Redraw => render_settings(),
                DownAct::CapturePressed => {
                    set_window_capture(hwnd);
                    render_settings();
                }
                DownAct::Drag => begin_caption_drag_and_clamp(hwnd),
                DownAct::Preview(cb, mode, opacity, font_sz) => {
                    cb(&mode, opacity, font_sz);
                }
                DownAct::None => {}
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            enum PostAct {
                None,
                Redraw,
                Close,
                Preview(ThemePreviewCallback, String, i32, i32),
                ResetBounds(Rc<dyn Fn()>),
                ResetPhrases(AppPaths),
                ClearClipboard(Rc<dyn Fn() -> bool>),
                OpenPhrases(AppPaths),
                SaveAndClose(Rc<dyn Fn(AppSettings)>, AppSettings, bool, bool),
            }
            let (had_press, act) = SETTINGS_STATE.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return (false, PostAct::None);
                };
                let Some(st) = guard.as_mut() else {
                    return (false, PostAct::None);
                };
                let Some(pressed) = st.pressed.take() else {
                    return (false, PostAct::None);
                };
                let m = st.gpu.content_metrics();
                let dd_item_h = m.settings_dd_item_h;
                let (mx, my) = lparam_point_dip(lparam, st.dpi);

                let post = match pressed {
                    PressedTarget::Close if close_btn_rect(st.win_w, m.title_bar_h).contains(mx, my) => {
                        PostAct::Close
                    }
                    PressedTarget::ResetDefault
                        if footer_reset_rect(st.win_w, st.win_h, &m).contains(mx, my) =>
                    {
                        st.draft = AppSettings::default();
                        st.pre_pass_pinned = false;
                        st.auto_start = false;
                        st.error_message = None;
                        st.hotkey_error_field = None;
                        PostAct::Preview(
                            Rc::clone(&st.callbacks.on_preview_theme),
                            st.draft.theme_mode.clone(),
                            st.draft.window_opacity,
                            st.draft.content_font_size,
                        )
                    }
                    PressedTarget::Save
                        if footer_save_rect(st.win_w, st.win_h, &m).contains(mx, my) =>
                    {
                        let save_err = [
                            (HotkeyField::Todo, st.draft.hotkey_todo_top_toggle.as_str()),
                            (HotkeyField::Clipboard, st.draft.hotkey_clipboard_toggle.as_str()),
                        ]
                        .into_iter()
                        .find_map(|(field, raw)| {
                            let Some(desc) = HotkeyDescriptor::parse(raw) else {
                                return Some((field, "快捷键格式无效，需含修饰键或 F1~F24"));
                            };
                            validate_global_hotkey(&st.draft, field, &desc)
                                .err()
                                .map(|msg| (field, msg))
                        });
                        if let Some((field, msg)) = save_err {
                            st.error_message = Some(msg.into());
                            st.hotkey_error_field = Some(field);
                            PostAct::Redraw
                        } else {
                            if st.draft.todo_is_pass_through {
                                st.draft.todo_is_pinned = true;
                            }
                            st.draft.quick_phrase_trigger_key =
                                normalize_quick_phrase_trigger_key(
                                    &st.draft.quick_phrase_trigger_key,
                                )
                                .to_string();
                            st.draft.content_font_size =
                                normalize_content_font_size(st.draft.content_font_size);
                            st.saved = true;
                            PostAct::SaveAndClose(
                                Rc::clone(&st.callbacks.on_save_settings),
                                st.draft.clone(),
                                st.auto_start,
                                st.original_auto_start,
                            )
                        }
                    }
                    PressedTarget::Control(id)
                        if viewport_rect(st.win_w, st.win_h, &m).contains(mx, my)
                            && !is_control_disabled(&st.draft, id) =>
                    {
                        if let Some(hit) =
                            st.hit_items.iter().find(|h| h.id == id && h.rect.contains(mx, my))
                        {
                            let rc = hit.rect;
                            if let Some(kind) = id.dropdown_kind() {
                                let count = dropdown_labels(kind).len();
                                let sel_idx = current_dropdown_selected_index(&st.draft, kind);
                                st.open_dropdown = Some((kind, rc));
                                st.dropdown_scroll = dropdown_initial_scroll(sel_idx, count, dd_item_h);
                                st.hovered_dropdown_opt = None;
                                PostAct::Redraw
                            } else {
                                match id {
                                    ControlId::ChkTodoExpand => {
                                        st.draft.todo_expanded_display =
                                            !st.draft.todo_expanded_display;
                                        PostAct::Redraw
                                    }
                                    ControlId::ChkTodoPass => {
                                        st.draft.todo_is_pass_through =
                                            !st.draft.todo_is_pass_through;
                                        if st.draft.todo_is_pass_through {
                                            st.pre_pass_pinned = st.draft.todo_is_pinned;
                                            st.draft.todo_is_pinned = true;
                                        } else {
                                            st.draft.todo_is_pinned = st.pre_pass_pinned;
                                        }
                                        PostAct::Redraw
                                    }
                                    ControlId::ChkTrayDbl => {
                                        st.draft.tray_double_click_todo_enabled =
                                            !st.draft.tray_double_click_todo_enabled;
                                        PostAct::Redraw
                                    }
                                    ControlId::BtnResetBounds if !st.bounds_reset_feedback => {
                                        st.bounds_reset_feedback = true;
                                        PostAct::ResetBounds(Rc::clone(
                                            &st.callbacks.on_reset_todo_bounds,
                                        ))
                                    }
                                    ControlId::ChkQuickPhrase => {
                                        st.draft.quick_phrase_enabled =
                                            !st.draft.quick_phrase_enabled;
                                        if !st.draft.quick_phrase_enabled
                                            && st.capturing == Some(HotkeyField::QuickPhraseTrigger)
                                        {
                                            st.capturing = None;
                                            set_hotkey_capturing(false);
                                        }
                                        PostAct::Redraw
                                    }
                                    ControlId::BtnEditPhrases => {
                                        PostAct::OpenPhrases(st.paths.clone())
                                    }
                                    ControlId::BtnResetPhrases if !st.phrases_reset_feedback => {
                                        PostAct::ResetPhrases(st.paths.clone())
                                    }
                                    ControlId::ChkPasteMon => {
                                        st.draft.paste_enable_monitoring =
                                            !st.draft.paste_enable_monitoring;
                                        if !st.draft.paste_enable_monitoring {
                                            if st.capturing == Some(HotkeyField::Clipboard) {
                                                st.capturing = None;
                                                set_hotkey_capturing(false);
                                            }
                                            if matches!(
                                                st.open_dropdown,
                                                Some((
                                                    DropdownKind::PasteMaxItems
                                                        | DropdownKind::ImageDays
                                                        | DropdownKind::ImageMaxMb,
                                                    _
                                                ))
                                            ) {
                                                st.open_dropdown = None;
                                            }
                                        }
                                        PostAct::Redraw
                                    }
                                    ControlId::ChkPasteDedup => {
                                        st.draft.paste_enable_text_deduplication =
                                            !st.draft.paste_enable_text_deduplication;
                                        PostAct::Redraw
                                    }
                                    ControlId::ChkPasteMoveTop => {
                                        st.draft.paste_move_to_top_on_use =
                                            !st.draft.paste_move_to_top_on_use;
                                        PostAct::Redraw
                                    }
                                    ControlId::ChkPasteScroll => {
                                        st.draft.paste_remember_scroll_position =
                                            !st.draft.paste_remember_scroll_position;
                                        PostAct::Redraw
                                    }
                                    ControlId::ChkAutoStart => {
                                        st.auto_start = !st.auto_start;
                                        PostAct::Redraw
                                    }
                                    ControlId::BtnClearClipboard
                                        if !st.clipboard_clear_feedback =>
                                    {
                                        PostAct::ClearClipboard(Rc::clone(
                                            &st.callbacks.on_clear_clipboard_unpinned,
                                        ))
                                    }
                                    _ => PostAct::Redraw,
                                }
                            }
                        } else {
                            PostAct::Redraw
                        }
                    }
                    _ => PostAct::Redraw,
                };
                (true, post)
            });
            if had_press {
                release_window_capture();
            }

            match act {
                PostAct::Redraw => render_settings(),
                PostAct::Close => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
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
                    render_settings();
                    if confirm_native_yes_no(
                        hwnd,
                        "重置常用短语",
                        "确定要恢复内置默认短语并覆盖当前短语库吗？此操作不可撤销。",
                    ) {
                        if reset_default_phrases(&paths) {
                            let alive = SETTINGS_STATE.with(|cell| {
                                if let Ok(mut guard) = cell.try_borrow_mut()
                                    && let Some(st) = guard.as_mut()
                                {
                                    st.phrases_reset_feedback = true;
                                    return true;
                                }
                                false
                            });
                            if alive {
                                unsafe {
                                    let _ = SetTimer(
                                        Some(hwnd),
                                        TIMER_RESET_PHRASES_FEEDBACK,
                                        1500,
                                        None,
                                    );
                                }
                                render_settings();
                            }
                        } else {
                            beep_warning();
                        }
                    }
                }
                PostAct::ClearClipboard(cb) => {
                    render_settings();
                    if confirm_native_yes_no(
                        hwnd,
                        "清空剪贴板历史",
                        "确定要永久清空全部未置顶的剪贴板记录吗？（已置顶条目将保留）",
                    ) {
                        if cb() {
                            let alive = SETTINGS_STATE.with(|cell| {
                                if let Ok(mut guard) = cell.try_borrow_mut()
                                    && let Some(st) = guard.as_mut()
                                {
                                    st.clipboard_clear_feedback = true;
                                    return true;
                                }
                                false
                            });
                            if alive {
                                unsafe {
                                    let _ = SetTimer(
                                        Some(hwnd),
                                        TIMER_CLEAR_CLIPBOARD_FEEDBACK,
                                        1500,
                                        None,
                                    );
                                }
                                render_settings();
                            }
                        } else {
                            beep_warning();
                        }
                    }
                }
                PostAct::OpenPhrases(paths) => {
                    render_settings();
                    open_phrases_file_in_notepad(&paths);
                }
                PostAct::SaveAndClose(cb, new_settings, auto_start, original_auto_start) => {
                    if !set_auto_start(auto_start) {
                        SETTINGS_STATE.with(|cell| {
                            if let Ok(mut guard) = cell.try_borrow_mut()
                                && let Some(st) = guard.as_mut()
                            {
                                st.auto_start = original_auto_start;
                            }
                        });
                        show_native_warning_box(
                            "开机自启设置失败",
                            "开机自启注册表写入失败（可能被安全软件拦截），已保持原开机自启状态。",
                        );
                    }
                    cb(new_settings);
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                PostAct::None => {}
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let need_draw = SETTINGS_STATE.with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .and_then(|mut g| g.as_mut().map(|st| st.pressed.take().is_some()))
                    .unwrap_or(false)
            });
            if need_draw {
                render_settings();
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
                && let Some((new_dpi, w_px, h_px)) =
                    apply_wm_dpichanged(hwnd, wparam, lparam, win_w, win_h)
            {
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
        let anchor = RectF::new(184.0, 200.0, 132.0, std_m.settings_ctrl_h);
        let pop_font = dropdown_popup_rect(anchor, FONT_SIZE_OPTS.len(), item_h, win_h, std_m.title_bar_h);
        let expected_h = 3.0 * item_h + DROPDOWN_PAD_Y * 2.0;
        assert_eq!(pop_font.h, expected_h);
        assert_eq!(dropdown_max_scroll(FONT_SIZE_OPTS.len(), item_h), item_h);

        assert_eq!(dropdown_initial_scroll(1, FONT_SIZE_OPTS.len(), item_h), 0.0);
        let bottom_scroll = dropdown_initial_scroll(3, FONT_SIZE_OPTS.len(), item_h);
        assert_eq!(bottom_scroll, item_h);
        let hit_last = dropdown_hit_option(
            pop_font,
            FONT_SIZE_OPTS.len(),
            bottom_scroll,
            item_h,
            pop_font.x + 20.0,
            pop_font.y + DROPDOWN_PAD_Y + 2.0 * item_h + 10.0,
        );
        assert_eq!(hit_last, Some(3));

        let pop_op = dropdown_popup_rect(anchor, OPACITY_OPTS.len(), item_h, win_h, std_m.title_bar_h);
        assert_eq!(pop_op.h, expected_h);
        assert_eq!(dropdown_max_scroll(OPACITY_OPTS.len(), item_h), 3.0 * item_h);

        let xl_m = content_typography_for(FONT_SIZE_EXTRA_LARGE);
        assert!(xl_m.settings_w > std_m.settings_w);
        assert!(xl_m.settings_dd_item_h > std_m.settings_dd_item_h);
        let xl_card_w = xl_m.settings_w - H_PAD * 2.0;
        let xl_ctrl_w = right_ctrl_w(xl_card_w);
        assert_eq!(xl_ctrl_w as i32 % 2, 0);
        let xl_label_w = xl_card_w - CARD_PAD_X * 2.0 - xl_ctrl_w - 8.0;
        assert!(xl_label_w >= 200.0);
    }
}
