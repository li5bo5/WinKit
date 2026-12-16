use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::Ime::{
    IME_CMODE_NATIVE, ImmGetContext, ImmGetConversionStatus, ImmGetDefaultIMEWnd,
    ImmGetOpenStatus, ImmReleaseContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS,
    KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_D, VK_DOWN, VK_ESCAPE,
    VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RETURN, VK_RMENU,
    VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_UP, VK_V, keybd_event,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EVENT_SYSTEM_FOREGROUND, GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo,
    GetWindowThreadProcessId, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSLLHOOKSTRUCT, PostMessageW,
    SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP,
    WM_IME_CONTROL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_RBUTTONDOWN,
    WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::domain::hotkey::{
    DoubleVAction, DoubleVStateMachine, HotkeyDescriptor, VK_V as HK_VK_V,
    parse_quick_phrase_trigger_vk, vk_to_name,
};
use crate::platform::win_layer::{is_desktop_class_window, is_explorer_renaming};

pub const WM_APP_HOTKEY_TODO: u32 = WM_APP + 101;
pub const WM_APP_HOTKEY_CLIPBOARD: u32 = WM_APP + 102;
pub const WM_APP_HOTKEY_ESC: u32 = WM_APP + 103;
pub const WM_APP_QUICK_PHRASE: u32 = WM_APP + 104;
pub const WM_APP_KEY_CAPTURED: u32 = WM_APP + 105;
pub const WM_APP_NOACTIVATE_NAV: u32 = WM_APP + 106;
pub const WM_APP_GLOBAL_MOUSE_DOWN: u32 = WM_APP + 108;
pub const WM_APP_NOACTIVATE_LOST: u32 = WM_APP + 109;
pub const WM_APP_DESKTOP_FOREGROUND: u32 = WM_APP + 112;
pub const WM_APP_WIN_D_DETECTED: u32 = WM_APP + 113;

pub const MOD_MASK_WIN: isize = 1 << 0;
pub const MOD_MASK_CTRL: isize = 1 << 1;
pub const MOD_MASK_ALT: isize = 1 << 2;
pub const MOD_MASK_SHIFT: isize = 1 << 3;

const IMC_GETCONVERSIONMODE: usize = 0x0001;
const IMC_GETOPENSTATUS: usize = 0x0005;
const IME_QUERY_TIMEOUT_MS: u32 = 40;

static DISPATCH_HWND_RAW: AtomicIsize = AtomicIsize::new(0);
static KB_HOOK_RAW: AtomicIsize = AtomicIsize::new(0);
static MOUSE_HOOK_RAW: AtomicIsize = AtomicIsize::new(0);
static FG_EVENT_HOOK_RAW: AtomicIsize = AtomicIsize::new(0);
static SELF_PID: AtomicU32 = AtomicU32::new(0);

static QUICK_PHRASE_ENABLED: AtomicBool = AtomicBool::new(true);
static QUICK_PHRASE_TRIGGER_VK: AtomicU32 = AtomicU32::new(HK_VK_V);
static CLIPBOARD_MONITOR_ENABLED: AtomicBool = AtomicBool::new(true);
static IS_CAPTURING_HOTKEY: AtomicBool = AtomicBool::new(false);
static CLIPBOARD_VISIBLE: AtomicBool = AtomicBool::new(false);
static QUICK_PHRASE_VISIBLE: AtomicBool = AtomicBool::new(false);
static TRAY_MENU_VISIBLE: AtomicBool = AtomicBool::new(false);
static CLIPBOARD_NOACTIVATE_TARGET: AtomicIsize = AtomicIsize::new(0);

static TODO_HOTKEY_PACKED: AtomicU32 = AtomicU32::new(0);
static CLIP_HOTKEY_PACKED: AtomicU32 = AtomicU32::new(0);

static DOUBLE_V_SM: Mutex<DoubleVStateMachine> = Mutex::new(DoubleVStateMachine::new());
static PENDING_TRIGGER_KEYUP: AtomicBool = AtomicBool::new(false);

fn pack_hotkey(desc: Option<HotkeyDescriptor>) -> u32 {
    match desc {
        None => 0,
        Some(d) => {
            (1u32 << 31)
                | (d.vk_code & 0xFFFF)
                | (if d.win { 1 << 16 } else { 0 })
                | (if d.ctrl { 1 << 17 } else { 0 })
                | (if d.alt { 1 << 18 } else { 0 })
                | (if d.shift { 1 << 19 } else { 0 })
        }
    }
}

fn matches_packed(packed: u32, vk: u32, win: bool, ctrl: bool, alt: bool, shift: bool) -> bool {
    if (packed & (1u32 << 31)) == 0 {
        return false;
    }
    let want_vk = packed & 0xFFFF;
    let want_win = (packed & (1 << 16)) != 0;
    let want_ctrl = (packed & (1 << 17)) != 0;
    let want_alt = (packed & (1 << 18)) != 0;
    let want_shift = (packed & (1 << 19)) != 0;
    vk == want_vk
        && win == want_win
        && ctrl == want_ctrl
        && alt == want_alt
        && shift == want_shift
}

fn reset_double_v_pending() {
    if let Ok(mut sm) = DOUBLE_V_SM.try_lock() {
        sm.reset();
    }
}

pub fn update_hook_config(
    todo_hotkey: &str,
    clipboard_hotkey: &str,
    clipboard_monitoring: bool,
    quick_phrase_enabled: bool,
    quick_phrase_trigger_key: &str,
) {
    TODO_HOTKEY_PACKED.store(pack_hotkey(HotkeyDescriptor::parse(todo_hotkey)), Ordering::Release);
    CLIP_HOTKEY_PACKED.store(
        pack_hotkey(HotkeyDescriptor::parse(clipboard_hotkey)),
        Ordering::Release,
    );
    CLIPBOARD_MONITOR_ENABLED.store(clipboard_monitoring, Ordering::Release);
    QUICK_PHRASE_ENABLED.store(quick_phrase_enabled, Ordering::Release);
    let trigger_vk = parse_quick_phrase_trigger_vk(quick_phrase_trigger_key);
    QUICK_PHRASE_TRIGGER_VK.store(trigger_vk, Ordering::Release);
    PENDING_TRIGGER_KEYUP.store(false, Ordering::Release);
    if let Ok(mut sm) = DOUBLE_V_SM.lock() {
        sm.set_target_vk(trigger_vk);
    }
}

pub fn set_hotkey_capturing(capturing: bool) {
    IS_CAPTURING_HOTKEY.store(capturing, Ordering::Release);
    if capturing {
        reset_double_v_pending();
    }
}

pub fn set_clipboard_popup_state(visible: bool, no_activate_target: Option<HWND>) {
    CLIPBOARD_VISIBLE.store(visible, Ordering::Release);
    CLIPBOARD_NOACTIVATE_TARGET.store(
        no_activate_target.map(|h| h.0 as isize).unwrap_or(0),
        Ordering::Release,
    );
}

pub fn set_quick_phrase_popup_visible(visible: bool) {
    QUICK_PHRASE_VISIBLE.store(visible, Ordering::Release);
}

pub fn set_tray_menu_visible(visible: bool) {
    TRAY_MENU_VISIBLE.store(visible, Ordering::Release);
}

pub struct GlobalHooksGuard {
    kb_ok: bool,
    mouse_ok: bool,
}

impl GlobalHooksGuard {
    pub fn install(dispatch_hwnd: HWND) -> Self {
        uninstall_global_hooks();
        DISPATCH_HWND_RAW.store(dispatch_hwnd.0 as isize, Ordering::Release);
        SELF_PID.store(std::process::id(), Ordering::Release);
        let (kb_ok, mouse_ok) = ensure_missing_hooks_installed();
        Self { kb_ok, mouse_ok }
    }

    pub fn install_status(&self) -> (bool, bool) {
        (self.kb_ok, self.mouse_ok)
    }

    pub fn retry_missing(&mut self, dispatch_hwnd: HWND) -> (bool, bool) {
        DISPATCH_HWND_RAW.store(dispatch_hwnd.0 as isize, Ordering::Release);
        SELF_PID.store(std::process::id(), Ordering::Release);
        let (kb_ok, mouse_ok) = ensure_missing_hooks_installed();
        self.kb_ok = kb_ok;
        self.mouse_ok = mouse_ok;
        (kb_ok, mouse_ok)
    }

    pub fn reinstall(&mut self, dispatch_hwnd: HWND) -> (bool, bool) {
        uninstall_global_hooks();
        self.retry_missing(dispatch_hwnd)
    }
}

fn ensure_missing_hooks_installed() -> (bool, bool) {
    unsafe {
        let hmod = GetModuleHandleW(None).ok().map(Into::into);
        let mut kb_ok = KB_HOOK_RAW.load(Ordering::Acquire) != 0;
        if !kb_ok
            && let Ok(h) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_kb_proc), hmod, 0)
        {
            KB_HOOK_RAW.store(h.0 as isize, Ordering::Release);
            kb_ok = true;
        }

        let mut mouse_ok = MOUSE_HOOK_RAW.load(Ordering::Acquire) != 0;
        if !mouse_ok
            && let Ok(h) = SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), hmod, 0)
        {
            MOUSE_HOOK_RAW.store(h.0 as isize, Ordering::Release);
            mouse_ok = true;
        }

        if FG_EVENT_HOOK_RAW.load(Ordering::Acquire) == 0 {
            let fg_ev = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(desktop_foreground_win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            if !fg_ev.is_invalid() {
                FG_EVENT_HOOK_RAW.store(fg_ev.0 as isize, Ordering::Release);
            }
        }
        (kb_ok, mouse_ok)
    }
}

fn uninstall_global_hooks() {
    let kb = KB_HOOK_RAW.swap(0, Ordering::AcqRel);
    if kb != 0 {
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(kb as *mut c_void));
        }
    }
    let ms = MOUSE_HOOK_RAW.swap(0, Ordering::AcqRel);
    if ms != 0 {
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(ms as *mut c_void));
        }
    }
    let fg_ev = FG_EVENT_HOOK_RAW.swap(0, Ordering::AcqRel);
    if fg_ev != 0 {
        unsafe {
            let _ = UnhookWinEvent(HWINEVENTHOOK(fg_ev as *mut c_void));
        }
    }
}

unsafe extern "system" fn desktop_foreground_win_event_proc(
    _h_win_event_hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    if event != EVENT_SYSTEM_FOREGROUND || hwnd.0.is_null() {
        return;
    }
    if is_desktop_class_window(hwnd) {
        let dispatch = HWND(DISPATCH_HWND_RAW.load(Ordering::Relaxed) as *mut c_void);
        if !dispatch.0.is_null() {
            unsafe {
                let _ = PostMessageW(
                    Some(dispatch),
                    WM_APP_DESKTOP_FOREGROUND,
                    WPARAM(hwnd.0 as usize),
                    LPARAM(0),
                );
            }
        }
    }
}

impl Drop for GlobalHooksGuard {
    fn drop(&mut self) {
        uninstall_global_hooks();
    }
}

fn is_modifier_vk(vk: u32) -> bool {
    matches!(
        vk as u16,
        x if x == VK_CONTROL.0
            || x == VK_LCONTROL.0
            || x == VK_RCONTROL.0
            || x == VK_MENU.0
            || x == VK_LMENU.0
            || x == VK_RMENU.0
            || x == VK_SHIFT.0
            || x == VK_LSHIFT.0
            || x == VK_RSHIFT.0
            || x == VK_LWIN.0
            || x == VK_RWIN.0
    )
}

#[inline]
pub fn is_vk_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { (GetAsyncKeyState(i32::from(vk.0)) as u16 & 0x8000) != 0 }
}

#[inline]
pub fn is_win_down() -> bool {
    is_vk_down(VK_LWIN) || is_vk_down(VK_RWIN)
}

#[inline]
fn suppress_menu_with_0xff() {
    unsafe {
        keybd_event(0xFF, 0, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(0xFF, 0, KEYEVENTF_KEYUP, 0);
    }
}

pub fn simulate_ctrl_v() {
    unsafe {
        let release_if_down = |vk: VIRTUAL_KEY, need_suppress: bool| {
            if is_vk_down(vk) {
                if need_suppress {
                    suppress_menu_with_0xff();
                }
                keybd_event(vk.0 as u8, 0, KEYEVENTF_KEYUP, 0);
            }
        };
        release_if_down(VK_LWIN, true);
        release_if_down(VK_RWIN, true);
        release_if_down(VK_LSHIFT, false);
        release_if_down(VK_RSHIFT, false);
        release_if_down(VK_LMENU, true);
        release_if_down(VK_RMENU, true);
        release_if_down(VK_LCONTROL, false);
        release_if_down(VK_RCONTROL, false);

        let inputs = [
            make_key_input(VK_CONTROL, KEYBD_EVENT_FLAGS(0)),
            make_key_input(VK_V, KEYBD_EVENT_FLAGS(0)),
            make_key_input(VK_V, KEYEVENTF_KEYUP),
            make_key_input(VK_CONTROL, KEYEVENTF_KEYUP),
        ];
        let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

fn make_key_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn is_chinese_input_mode_fast(fg_hwnd: HWND) -> bool {
    if fg_hwnd.0.is_null() {
        return false;
    }
    unsafe {
        let tid = GetWindowThreadProcessId(fg_hwnd, None);
        if tid == 0 {
            return false;
        }
        let hkl = GetKeyboardLayout(tid);
        let lang_id = (hkl.0 as usize & 0xFFFF) as u16;
        if !matches!(lang_id, 0x0804 | 0x0404 | 0x0C04 | 0x1404 | 0x1004) {
            return false;
        }

        // 低级钩子内禁止调 TSF/COM，仅用 40ms 超时消息查 Default IME
        let mut gti = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let target_hwnd = if GetGUIThreadInfo(tid, &mut gti).is_ok() && !gti.hwndFocus.0.is_null() {
            gti.hwndFocus
        } else {
            fg_hwnd
        };

        let mut def_ime = ImmGetDefaultIMEWnd(target_hwnd);
        if def_ime.0.is_null() && target_hwnd != fg_hwnd {
            def_ime = ImmGetDefaultIMEWnd(fg_hwnd);
        }

        if !def_ime.0.is_null() {
            let mut open_status = 0usize;
            let ok1 = SendMessageTimeoutW(
                def_ime,
                WM_IME_CONTROL,
                WPARAM(IMC_GETOPENSTATUS),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                IME_QUERY_TIMEOUT_MS,
                Some(&mut open_status),
            );
            if ok1.0 == 0 || open_status == 0 {
                return false;
            }
            let mut conv_mode = 0usize;
            let ok2 = SendMessageTimeoutW(
                def_ime,
                WM_IME_CONTROL,
                WPARAM(IMC_GETCONVERSIONMODE),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                IME_QUERY_TIMEOUT_MS,
                Some(&mut conv_mode),
            );
            if ok2.0 == 0 {
                return false;
            }
            return (conv_mode as u32 & IME_CMODE_NATIVE.0) != 0;
        }

        let mut ctx_hwnd = target_hwnd;
        let mut himc = ImmGetContext(ctx_hwnd);
        if himc.0.is_null() && target_hwnd != fg_hwnd {
            ctx_hwnd = fg_hwnd;
            himc = ImmGetContext(ctx_hwnd);
        }
        if !himc.0.is_null() {
            let open = ImmGetOpenStatus(himc).as_bool();
            let mut conv = windows::Win32::UI::Input::Ime::IME_CONVERSION_MODE(0);
            let mut sent = windows::Win32::UI::Input::Ime::IME_SENTENCE_MODE(0);
            let got = ImmGetConversionStatus(himc, Some(&mut conv), Some(&mut sent)).as_bool();
            let _ = ImmReleaseContext(ctx_hwnd, himc);
            if open && got {
                return (conv.0 & IME_CMODE_NATIVE.0) != 0;
            }
        }
    }
    false
}

unsafe extern "system" fn low_level_kb_proc(
    ncode: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if ncode >= 0 && lparam.0 != 0 {
        let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if (kb.flags.0 & LLKHF_INJECTED.0) == 0 {
            let msg = wparam.0 as u32;
            let vk = kb.vkCode;
            let dispatch = HWND(DISPATCH_HWND_RAW.load(Ordering::Relaxed) as *mut c_void);

            if msg == WM_KEYUP || msg == WM_SYSKEYUP {
                let trigger_vk = QUICK_PHRASE_TRIGGER_VK.load(Ordering::Acquire);
                if vk == trigger_vk {
                    if let Ok(mut sm) = DOUBLE_V_SM.try_lock() {
                        sm.on_key_up(vk);
                        PENDING_TRIGGER_KEYUP.store(false, Ordering::Release);
                    } else {
                        // 配置热重载瞬时锁竞争时不丢抬起事件，交由下一次按下前补消费
                        PENDING_TRIGGER_KEYUP.store(true, Ordering::Release);
                    }
                }
            } else if (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) && !dispatch.0.is_null() {
                let win = is_win_down();
                let ctrl = is_vk_down(VK_CONTROL);
                let alt = is_vk_down(VK_MENU);
                let shift = is_vk_down(VK_SHIFT);
                let any_mod = win || ctrl || alt || shift;

                if IS_CAPTURING_HOTKEY.load(Ordering::Acquire) {
                    if !is_modifier_vk(vk)
                        && vk != u32::from(VK_ESCAPE.0)
                        && vk_to_name(vk).is_some()
                    {
                        if win {
                            suppress_menu_with_0xff();
                        }
                        let mask = (if win { MOD_MASK_WIN } else { 0 })
                            | (if ctrl { MOD_MASK_CTRL } else { 0 })
                            | (if alt { MOD_MASK_ALT } else { 0 })
                            | (if shift { MOD_MASK_SHIFT } else { 0 });
                        unsafe {
                            let _ = PostMessageW(
                                Some(dispatch),
                                WM_APP_KEY_CAPTURED,
                                WPARAM(vk as usize),
                                LPARAM(mask),
                            );
                        }
                        return LRESULT(1);
                    }
                    return next_kb_hook(ncode, wparam, lparam);
                }

                if vk == u32::from(VK_ESCAPE.0)
                    && !any_mod
                    && (TRAY_MENU_VISIBLE.load(Ordering::Acquire)
                        || QUICK_PHRASE_VISIBLE.load(Ordering::Acquire)
                        || CLIPBOARD_VISIBLE.load(Ordering::Acquire))
                {
                    reset_double_v_pending();
                    unsafe {
                        let _ = PostMessageW(Some(dispatch), WM_APP_HOTKEY_ESC, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(1);
                }

                let no_act_target = CLIPBOARD_NOACTIVATE_TARGET.load(Ordering::Acquire);
                if no_act_target != 0
                    && !any_mod
                    && CLIPBOARD_VISIBLE.load(Ordering::Acquire)
                    && (vk == u32::from(VK_UP.0)
                        || vk == u32::from(VK_DOWN.0)
                        || vk == u32::from(VK_RETURN.0))
                {
                    let fg = unsafe { GetForegroundWindow() };
                    if fg.0 as isize == no_act_target && is_explorer_renaming(fg) {
                        reset_double_v_pending();
                        unsafe {
                            let _ = PostMessageW(
                                Some(dispatch),
                                WM_APP_NOACTIVATE_NAV,
                                WPARAM(vk as usize),
                                LPARAM(0),
                            );
                        }
                        return LRESULT(1);
                    }
                    CLIPBOARD_NOACTIVATE_TARGET.store(0, Ordering::Release);
                    unsafe {
                        let _ = PostMessageW(
                            Some(dispatch),
                            WM_APP_NOACTIVATE_LOST,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }

                let todo_hk = TODO_HOTKEY_PACKED.load(Ordering::Acquire);
                if matches_packed(todo_hk, vk, win, ctrl, alt, shift) {
                    reset_double_v_pending();
                    if win {
                        suppress_menu_with_0xff();
                    }
                    unsafe {
                        let _ = PostMessageW(Some(dispatch), WM_APP_HOTKEY_TODO, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(1);
                }

                if CLIPBOARD_MONITOR_ENABLED.load(Ordering::Acquire) {
                    let clip_hk = CLIP_HOTKEY_PACKED.load(Ordering::Acquire);
                    if matches_packed(clip_hk, vk, win, ctrl, alt, shift) {
                        reset_double_v_pending();
                        if win {
                            suppress_menu_with_0xff();
                        }
                        unsafe {
                            let _ = PostMessageW(
                                Some(dispatch),
                                WM_APP_HOTKEY_CLIPBOARD,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                        return LRESULT(1);
                    }
                }

                // 桌面原本已有焦点时按 Win+D 不触发前景切换事件，需额外异步通知
                if win && !ctrl && !alt && !shift && vk == u32::from(VK_D.0) {
                    unsafe {
                        let _ = PostMessageW(
                            Some(dispatch),
                            WM_APP_WIN_D_DETECTED,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }

                let qp_enabled = QUICK_PHRASE_ENABLED.load(Ordering::Acquire);
                if qp_enabled {
                    let trigger_vk = QUICK_PHRASE_TRIGGER_VK.load(Ordering::Acquire);
                    if any_mod || vk != trigger_vk {
                        reset_double_v_pending();
                    } else {
                        // 先判抬起态以跳过长按重复，避免持锁或频繁触发跨进程 IME 查询
                        let released = if let Ok(mut sm) = DOUBLE_V_SM.try_lock() {
                            if PENDING_TRIGGER_KEYUP.swap(false, Ordering::AcqRel) {
                                sm.on_key_up(trigger_vk);
                            }
                            sm.is_trigger_key_released(vk)
                        } else {
                            false
                        };

                        if released {
                            let fg = unsafe { GetForegroundWindow() };
                            let mut fg_pid = 0u32;
                            if !fg.0.is_null() {
                                unsafe {
                                    let _ = GetWindowThreadProcessId(fg, Some(&mut fg_pid));
                                }
                            }
                            let is_self =
                                fg.0.is_null() || fg_pid == SELF_PID.load(Ordering::Relaxed);
                            let is_zh = if !is_self {
                                is_chinese_input_mode_fast(fg)
                            } else {
                                false
                            };
                            let now_ms = unsafe { GetTickCount64() } as i64;

                            let action = if let Ok(mut sm) = DOUBLE_V_SM.try_lock() {
                                sm.on_key_down(vk, false, true, is_zh, is_self, now_ms)
                            } else {
                                DoubleVAction::PassThrough
                            };

                            if action == DoubleVAction::TriggerAndConsume {
                                unsafe {
                                    let _ = PostMessageW(
                                        Some(dispatch),
                                        WM_APP_QUICK_PHRASE,
                                        WPARAM(fg.0 as usize),
                                        LPARAM(0),
                                    );
                                }
                                return LRESULT(1);
                            }
                        }
                    }
                }
            }
        }
    }
    next_kb_hook(ncode, wparam, lparam)
}

fn next_kb_hook(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let raw = KB_HOOK_RAW.load(Ordering::Relaxed);
    let hhk = if raw != 0 {
        Some(HHOOK(raw as *mut c_void))
    } else {
        None
    };
    unsafe { CallNextHookEx(hhk, ncode, wparam, lparam) }
}

unsafe extern "system" fn low_level_mouse_proc(
    ncode: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if ncode >= 0 && lparam.0 != 0 {
        let msg = wparam.0 as u32;
        if (msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN || msg == WM_MBUTTONDOWN)
            && (CLIPBOARD_VISIBLE.load(Ordering::Acquire)
                || QUICK_PHRASE_VISIBLE.load(Ordering::Acquire)
                || TRAY_MENU_VISIBLE.load(Ordering::Acquire))
        {
            let dispatch = HWND(DISPATCH_HWND_RAW.load(Ordering::Relaxed) as *mut c_void);
            if !dispatch.0.is_null() {
                let ms = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
                unsafe {
                    let _ = PostMessageW(
                        Some(dispatch),
                        WM_APP_GLOBAL_MOUSE_DOWN,
                        WPARAM(ms.pt.x as isize as usize),
                        LPARAM(ms.pt.y as isize),
                    );
                }
            }
        }
    }
    let raw = MOUSE_HOOK_RAW.load(Ordering::Relaxed);
    let hhk = if raw != 0 {
        Some(HHOOK(raw as *mut c_void))
    } else {
        None
    };
    unsafe { CallNextHookEx(hhk, ncode, wparam, lparam) }
}
