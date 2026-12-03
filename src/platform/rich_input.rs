//! Msftedit.dll 无窗口富文本服务（`ITextServices2` + `ITextHost2` + `TXTBIT_D2DDWRITE`）正式封装。
//!
//! 实机排雷底线（见 `research/02-windows-rs-com-apis.md`）：
//! 1. `windows 0.62.2` 中 `ITextServices2` / `ITextHost` / `ITextHost2` 编译期 IID 为全零，须从 `msftedit.dll` 动态读取；
//! 2. 严禁开启 `TXTBIT_ADVANCEDINPUT (0x2000_0000)`，改用 `TXTBIT_D2DDWRITE | TXTBIT_AUTOWORDSEL | TXTBIT_SAVESELECTION`；
//! 3. `TxDrawD2D` 期间必须将 `d2d_ctx.SetDpi(dc_dpi, dc_dpi)`，绘制逻辑光标切回 `96 DPI`；
//! 4. `th_get_extent` 与 `CHARFORMAT2W::yHeight` 统一按 `system_dc_dpi()` 换算；
//! 5. `Shift+Enter` 用 `EM_REPLACESEL` 插入 `\r\n`，`TxGetText` 不剥离末尾换行；未聚焦禁用容器默认高度作为 `caret_h`。

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    COLORREF, E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, E_POINTER, HWND, LPARAM, LRESULT,
    POINT, RECT, RECTL, S_FALSE, S_OK, SIZE, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ROUNDED_RECT, ID2D1DeviceContext, ID2D1RenderTarget,
};
use windows::Win32::Graphics::Gdi::{
    COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, ClientToScreen,
    DEFAULT_CHARSET, DEFAULT_PITCH, FF_SWISS, FONT_CHARSET, GetDC, GetDeviceCaps, GetSysColor,
    HBITMAP, HDC, HPALETTE, HRGN, LOGPIXELSY, ReleaseDC, SYS_COLOR_INDEX, ScreenToClient,
};
use windows::Win32::System::Com::DVASPECT_CONTENT;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::RichEdit::{
    CARET_NULL, CFM_CHARSET, CFM_COLOR, CFM_FACE, CFM_SIZE, CFM_WEIGHT, CHARFORMAT2W, CHARFORMATW,
    CHARRANGE, EM_EXGETSEL, EM_EXLIMITTEXT, EM_EXSETSEL, EM_SETEDITSTYLE, EM_SETEDITSTYLEEX,
    EM_SETEVENTMASK, EM_SETLANGOPTIONS, ENM_CHANGE, ENM_IMECHANGE, ENM_REQUESTRESIZE,
    ENM_SELCHANGE, IMF_AUTOFONT, IMF_DUALFONT, IMF_UIFONTS, ITextHost_Vtbl, ITextHost2_Vtbl,
    ITextServices2, PARAFORMAT, PFA_LEFT, PFM_ALIGNMENT, SES_LOGICALCARET, SES_XLTCRCRLFTOCR,
    TXTBACK_TRANSPARENT, TXTBACKSTYLE, TXTBIT_AUTOWORDSEL, TXTBIT_CHARFORMATCHANGE,
    TXTBIT_CLIENTRECTCHANGE, TXTBIT_D2DDWRITE, TXTBIT_MAXLENGTHCHANGE, TXTBIT_MULTILINE,
    TXTBIT_PARAFORMATCHANGE, TXTBIT_SAVESELECTION, TXTBIT_WORDWRAP, TXTNS_FITTOCONTENT2,
    TXTVIEW_ACTIVE, TXTVIEW_INACTIVE,
};
use windows::Win32::UI::Controls::{EM_EMPTYUNDOBUFFER, EM_GETLINECOUNT, EM_REPLACESEL};
use windows::Win32::UI::Input::Ime::{
    CANDIDATEFORM, CFS_EXCLUDE, CFS_POINT, COMPOSITIONFORM, GCS_COMPSTR, HIMC, IACE_DEFAULT,
    ImmAssociateContextEx, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext,
    ImmSetCandidateWindow, ImmSetCompositionWindow,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, ReleaseCapture, SetCapture, SetFocus,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateCaret, DestroyCaret, EN_CHANGE, ES_AUTOHSCROLL, ES_AUTOVSCROLL, GWL_EXSTYLE, GWL_STYLE,
    GetCaretBlinkTime, GetWindowLongW, HCURSOR, HideCaret, IDC_IBEAM, KillTimer, LoadCursorW,
    SCROLL_WINDOW_FLAGS, SCROLLBAR_CONSTANTS, SetCaretPos, SetCursor, SetTimer, ShowCaret, WM_CHAR,
    WM_DEADCHAR, WM_IME_CHAR, WM_IME_COMPOSITION, WM_IME_COMPOSITIONFULL, WM_IME_CONTROL,
    WM_IME_ENDCOMPOSITION, WM_IME_KEYDOWN, WM_IME_KEYUP, WM_IME_NOTIFY, WM_IME_REQUEST,
    WM_IME_SELECT, WM_IME_SETCONTEXT, WM_IME_STARTCOMPOSITION, WM_INPUTLANGCHANGE,
    WM_INPUTLANGCHANGEREQUEST, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SETFOCUS, WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WM_UNICHAR,
};
use windows::core::{
    BOOL, BSTR, Error, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PCWSTR, Result, s, w,
};

type CreateTextServicesFn = unsafe extern "system" fn(
    punk_outer: *mut c_void,
    p_itexthost: *mut c_void,
    pp_unk: *mut *mut c_void,
) -> HRESULT;

struct MsfteditApi {
    create_fn: CreateTextServicesFn,
    iid_its2: GUID,
    iid_host: GUID,
    iid_host2: GUID,
}

static MSFTEDIT: OnceLock<std::result::Result<MsfteditApi, String>> = OnceLock::new();

fn get_msftedit() -> Result<&'static MsfteditApi> {
    let res = MSFTEDIT.get_or_init(|| unsafe {
        let hmod = LoadLibraryW(w!("msftedit.dll"))
            .map_err(|e| format!("LoadLibraryW(msftedit.dll) 失败: {e}"))?;
        let create_ptr = GetProcAddress(hmod, s!("CreateTextServices"))
            .ok_or_else(|| "未找到 CreateTextServices 导出符号".to_string())?;

        let read_guid = |sym: windows::core::PCSTR, name: &str| -> std::result::Result<GUID, String> {
            let p = GetProcAddress(hmod, sym).ok_or_else(|| format!("未找到 {name} 导出 GUID"))?;
            Ok(*(p as *const GUID))
        };

        Ok(MsfteditApi {
            create_fn: std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                CreateTextServicesFn,
            >(create_ptr),
            iid_its2: read_guid(s!("IID_ITextServices2"), "IID_ITextServices2")?,
            iid_host: read_guid(s!("IID_ITextHost"), "IID_ITextHost")?,
            iid_host2: read_guid(s!("IID_ITextHost2"), "IID_ITextHost2")?,
        })
    });

    match res {
        Ok(api) => Ok(api),
        Err(msg) => Err(Error::new(E_FAIL, msg.as_str())),
    }
}

/// 无窗口富文本输入框模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKind {
    SingleLineSearch { max_chars: u32 },
    MultiLineTodo,
}

#[repr(C)]
struct NativeTextHost {
    vtbl: *const ITextHost2_Vtbl,
    ref_count: AtomicU32,
    iid_host: GUID,
    iid_host2: GUID,

    hwnd: Cell<HWND>,
    timer_base: usize,
    kind: EditKind,

    rect_px: Cell<RECT>,
    dpi: Cell<u32>,
    is_dark: AtomicBool,

    char_fmt: Cell<CHARFORMAT2W>,
    para_fmt: Cell<PARAFORMAT>,

    caret_x: AtomicI32,
    caret_y: AtomicI32,
    caret_w: AtomicI32,
    caret_h: AtomicI32,
    caret_flags: AtomicI32,
    last_caret_touch_ms: Cell<Instant>,

    has_capture: AtomicBool,
    needs_redraw: AtomicBool,
    text_changed: AtomicBool,
}

static NATIVE_TEXT_HOST_VTBL: ITextHost2_Vtbl = ITextHost2_Vtbl {
    base__: ITextHost_Vtbl {
        base__: IUnknown_Vtbl {
            QueryInterface: th_query_interface,
            AddRef: th_add_ref,
            Release: th_release,
        },
        TxGetDC: th_get_dc,
        TxReleaseDC: th_release_dc,
        TxShowScrollBar: th_show_scroll_bar,
        TxEnableScrollBar: th_enable_scroll_bar,
        TxSetScrollRange: th_set_scroll_range,
        TxSetScrollPos: th_set_scroll_pos,
        TxInvalidateRect: th_invalidate_rect,
        TxViewChange: th_view_change,
        TxCreateCaret: th_create_caret,
        TxShowCaret: th_show_caret,
        TxSetCaretPos: th_set_caret_pos,
        TxSetTimer: th_set_timer,
        TxKillTimer: th_kill_timer,
        TxScrollWindowEx: th_scroll_window_ex,
        TxSetCapture: th_set_capture,
        TxSetFocus: th_set_focus,
        TxSetCursor: th_set_cursor,
        TxScreenToClient: th_screen_to_client,
        TxClientToScreen: th_client_to_screen,
        TxActivate: th_activate,
        TxDeactivate: th_deactivate,
        TxGetClientRect: th_get_client_rect,
        TxGetViewInset: th_get_view_inset,
        TxGetCharFormat: th_get_char_format,
        TxGetParaFormat: th_get_para_format,
        TxGetSysColor: th_get_sys_color,
        TxGetBackStyle: th_get_back_style,
        TxGetMaxLength: th_get_max_length,
        TxGetScrollBars: th_get_scroll_bars,
        TxGetPasswordChar: th_get_password_char,
        TxGetAcceleratorPos: th_get_accelerator_pos,
        TxGetExtent: th_get_extent,
        OnTxCharFormatChange: th_on_char_format_change,
        OnTxParaFormatChange: th_on_para_format_change,
        TxGetPropertyBits: th_get_property_bits,
        TxNotify: th_notify,
        TxImmGetContext: th_imm_get_context,
        TxImmReleaseContext: th_imm_release_context,
        TxGetSelectionBarWidth: th_get_selection_bar_width,
    },
    TxIsDoubleClickPending: th2_is_double_click_pending,
    TxGetWindow: th2_get_window,
    TxSetForegroundWindow: th2_set_foreground_window,
    TxGetPalette: th2_get_palette,
    TxGetEastAsianFlags: th2_get_east_asian_flags,
    TxSetCursor2: th2_set_cursor2,
    TxFreeTextServicesNotification: th2_free_text_services_notification,
    TxGetEditStyle: th2_get_edit_style,
    TxGetWindowStyles: th2_get_window_styles,
    TxShowDropCaret: th2_show_drop_caret,
    TxDestroyCaret: th2_destroy_caret,
    TxGetHorzExtent: th2_get_horz_extent,
};

impl NativeTextHost {
    fn property_bits(&self) -> u32 {
        let base = TXTBIT_D2DDWRITE | TXTBIT_AUTOWORDSEL | TXTBIT_SAVESELECTION;
        match self.kind {
            EditKind::SingleLineSearch { .. } => base,
            EditKind::MultiLineTodo => base | TXTBIT_MULTILINE | TXTBIT_WORDWRAP,
        }
    }

    fn sync_ime_candidate_rect(&self, x: i32, y: i32) {
        let hwnd = self.hwnd.get();
        if hwnd.0.is_null() {
            return;
        }
        unsafe {
            let himc = ImmGetContext(hwnd);
            if !himc.0.is_null() {
                let cw = self.caret_w.load(Ordering::Relaxed).max(1);
                let ch = self.caret_h.load(Ordering::Relaxed).max(16);
                let rc = self.rect_px.get();

                let comp = COMPOSITIONFORM {
                    dwStyle: CFS_POINT,
                    ptCurrentPos: POINT { x, y },
                    rcArea: rc,
                };
                let _ = ImmSetCompositionWindow(himc, &comp);

                let cand = CANDIDATEFORM {
                    dwIndex: 0,
                    dwStyle: CFS_EXCLUDE,
                    ptCurrentPos: POINT { x, y: y + ch },
                    rcArea: RECT {
                        left: x,
                        top: y,
                        right: x + cw + 2,
                        bottom: y + ch + 2,
                    },
                };
                let _ = ImmSetCandidateWindow(himc, &cand);
                let _ = ImmReleaseContext(hwnd, himc);
            }
        }
    }
}

unsafe fn host_ref<'a>(this: *mut c_void) -> &'a NativeTextHost {
    unsafe { &*(this as *const NativeTextHost) }
}

unsafe extern "system" fn th_query_interface(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe {
        *ppv = ptr::null_mut();
        if riid.is_null() {
            return E_INVALIDARG;
        }
        let host = host_ref(this);
        let iid = *riid;
        if iid == IUnknown::IID || iid == host.iid_host || iid == host.iid_host2 {
            host.ref_count.fetch_add(1, Ordering::Relaxed);
            *ppv = this;
            S_OK
        } else {
            E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn th_add_ref(this: *mut c_void) -> u32 {
    let host = unsafe { host_ref(this) };
    host.ref_count.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn th_release(this: *mut c_void) -> u32 {
    let host = unsafe { host_ref(this) };
    let prev = host.ref_count.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        unsafe {
            drop(Box::from_raw(this as *mut NativeTextHost));
        }
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn th_get_dc(this: *mut c_void) -> HDC {
    let host = unsafe { host_ref(this) };
    let hwnd = host.hwnd.get();
    unsafe { GetDC(if hwnd.0.is_null() { None } else { Some(hwnd) }) }
}

unsafe extern "system" fn th_release_dc(this: *mut c_void, hdc: HDC) -> i32 {
    let host = unsafe { host_ref(this) };
    let hwnd = host.hwnd.get();
    unsafe { ReleaseDC(if hwnd.0.is_null() { None } else { Some(hwnd) }, hdc) }
}

unsafe extern "system" fn th_show_scroll_bar(_this: *mut c_void, _fnbar: i32, _fshow: BOOL) -> BOOL {
    BOOL(1)
}

unsafe extern "system" fn th_enable_scroll_bar(
    _this: *mut c_void,
    _fusbflags: SCROLLBAR_CONSTANTS,
    _fuarrowflags: i32,
) -> BOOL {
    BOOL(1)
}

unsafe extern "system" fn th_set_scroll_range(
    _this: *mut c_void,
    _fnbar: i32,
    _nminpos: i32,
    _nmaxpos: i32,
    _fredraw: BOOL,
) -> BOOL {
    BOOL(1)
}

unsafe extern "system" fn th_set_scroll_pos(
    _this: *mut c_void,
    _fnbar: i32,
    _npos: i32,
    _fredraw: BOOL,
) -> BOOL {
    BOOL(1)
}

unsafe extern "system" fn th_invalidate_rect(this: *mut c_void, _prc: *mut RECT, _fmode: BOOL) {
    let host = unsafe { host_ref(this) };
    host.needs_redraw.store(true, Ordering::Relaxed);
}

unsafe extern "system" fn th_view_change(this: *mut c_void, _fupdate: BOOL) {
    let host = unsafe { host_ref(this) };
    host.needs_redraw.store(true, Ordering::Relaxed);
}

unsafe extern "system" fn th_create_caret(
    this: *mut c_void,
    hbmp: HBITMAP,
    xwidth: i32,
    yheight: i32,
) -> BOOL {
    let host = unsafe { host_ref(this) };
    let flags = hbmp.0 as isize as i32;
    let w = xwidth.max(1);
    let h = yheight.max(1);
    host.caret_flags.store(flags, Ordering::Relaxed);
    host.caret_w.store(w, Ordering::Relaxed);
    host.caret_h.store(h, Ordering::Relaxed);
    host.last_caret_touch_ms.set(Instant::now());
    host.needs_redraw.store(true, Ordering::Relaxed);

    let hwnd = host.hwnd.get();
    if !hwnd.0.is_null() {
        unsafe {
            let _ = CreateCaret(hwnd, None, w, h);
        }
    }
    BOOL(1)
}

unsafe extern "system" fn th_show_caret(this: *mut c_void, fshow: BOOL) -> BOOL {
    let host = unsafe { host_ref(this) };
    host.needs_redraw.store(true, Ordering::Relaxed);
    let hwnd = host.hwnd.get();
    if !hwnd.0.is_null() {
        unsafe {
            if fshow.as_bool() {
                let _ = ShowCaret(Some(hwnd));
            } else {
                let _ = HideCaret(Some(hwnd));
            }
        }
    }
    BOOL(1)
}

unsafe extern "system" fn th_set_caret_pos(this: *mut c_void, x: i32, y: i32) -> BOOL {
    let host = unsafe { host_ref(this) };
    let prev_x = host.caret_x.swap(x, Ordering::Relaxed);
    let prev_y = host.caret_y.swap(y, Ordering::Relaxed);
    if prev_x != x || prev_y != y {
        host.last_caret_touch_ms.set(Instant::now());
    }
    host.needs_redraw.store(true, Ordering::Relaxed);

    let hwnd = host.hwnd.get();
    if !hwnd.0.is_null() {
        unsafe {
            let _ = SetCaretPos(x, y);
        }
        host.sync_ime_candidate_rect(x, y);
    }
    BOOL(1)
}

unsafe extern "system" fn th_set_timer(this: *mut c_void, idtimer: u32, utimeout: u32) -> BOOL {
    let host = unsafe { host_ref(this) };
    let hwnd = host.hwnd.get();
    if hwnd.0.is_null() {
        return BOOL(1);
    }
    unsafe {
        let res = SetTimer(Some(hwnd), host.timer_base + idtimer as usize, utimeout, None);
        BOOL::from(res != 0)
    }
}

unsafe extern "system" fn th_kill_timer(this: *mut c_void, idtimer: u32) {
    let host = unsafe { host_ref(this) };
    let hwnd = host.hwnd.get();
    if !hwnd.0.is_null() {
        unsafe {
            let _ = KillTimer(Some(hwnd), host.timer_base + idtimer as usize);
        }
    }
}

unsafe extern "system" fn th_scroll_window_ex(
    this: *mut c_void,
    _dx: i32,
    _dy: i32,
    _lprcscroll: *mut RECT,
    _lprcclip: *mut RECT,
    _hrgnupdate: HRGN,
    _lprcupdate: *mut RECT,
    _fuscroll: SCROLL_WINDOW_FLAGS,
) {
    let host = unsafe { host_ref(this) };
    host.needs_redraw.store(true, Ordering::Relaxed);
}

unsafe extern "system" fn th_set_capture(this: *mut c_void, fcapture: BOOL) {
    let host = unsafe { host_ref(this) };
    host.has_capture.store(fcapture.as_bool(), Ordering::Relaxed);
    let hwnd = host.hwnd.get();
    if !hwnd.0.is_null() {
        unsafe {
            if fcapture.as_bool() {
                let _ = SetCapture(hwnd);
            } else if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
        }
    }
}

unsafe extern "system" fn th_set_focus(this: *mut c_void) {
    let host = unsafe { host_ref(this) };
    let hwnd = host.hwnd.get();
    if !hwnd.0.is_null() {
        unsafe {
            if GetFocus() != hwnd {
                let _ = SetFocus(Some(hwnd));
            }
        }
    }
}

unsafe extern "system" fn th_set_cursor(this: *mut c_void, hcur: HCURSOR, ftext: BOOL) {
    let _ = unsafe { th2_set_cursor2(this, hcur, ftext) };
}

unsafe extern "system" fn th_screen_to_client(this: *mut c_void, lppt: *mut POINT) -> BOOL {
    if lppt.is_null() {
        return BOOL(0);
    }
    let host = unsafe { host_ref(this) };
    let hwnd = host.hwnd.get();
    if hwnd.0.is_null() {
        return BOOL(1);
    }
    unsafe { ScreenToClient(hwnd, lppt) }
}

unsafe extern "system" fn th_client_to_screen(this: *mut c_void, lppt: *mut POINT) -> BOOL {
    if lppt.is_null() {
        return BOOL(0);
    }
    let host = unsafe { host_ref(this) };
    let hwnd = host.hwnd.get();
    if hwnd.0.is_null() {
        return BOOL(1);
    }
    unsafe { ClientToScreen(hwnd, lppt) }
}

unsafe extern "system" fn th_activate(_this: *mut c_void, ploldstate: *mut i32) -> HRESULT {
    if !ploldstate.is_null() {
        unsafe {
            *ploldstate = 1;
        }
    }
    S_OK
}

unsafe extern "system" fn th_deactivate(_this: *mut c_void, _lnewstate: i32) -> HRESULT {
    S_OK
}

unsafe extern "system" fn th_get_client_rect(this: *mut c_void, prc: *mut RECT) -> HRESULT {
    if prc.is_null() {
        return E_POINTER;
    }
    let host = unsafe { host_ref(this) };
    unsafe {
        *prc = host.rect_px.get();
    }
    S_OK
}

unsafe extern "system" fn th_get_view_inset(_this: *mut c_void, prc: *mut RECT) -> HRESULT {
    if prc.is_null() {
        return E_POINTER;
    }
    unsafe {
        *prc = RECT::default();
    }
    S_OK
}

unsafe extern "system" fn th_get_char_format(
    this: *mut c_void,
    ppcf: *const *const CHARFORMATW,
) -> HRESULT {
    if ppcf.is_null() {
        return E_POINTER;
    }
    let host = unsafe { host_ref(this) };
    unsafe {
        let cf2_ptr = host.char_fmt.as_ptr();
        *(ppcf as *mut *const CHARFORMATW) = cf2_ptr as *const CHARFORMATW;
    }
    S_OK
}

unsafe extern "system" fn th_get_para_format(
    this: *mut c_void,
    pppf: *const *const PARAFORMAT,
) -> HRESULT {
    if pppf.is_null() {
        return E_POINTER;
    }
    let host = unsafe { host_ref(this) };
    unsafe {
        *(pppf as *mut *const PARAFORMAT) = host.para_fmt.as_ptr() as *const PARAFORMAT;
    }
    S_OK
}

unsafe extern "system" fn th_get_sys_color(
    this: *mut c_void,
    nindex: SYS_COLOR_INDEX,
) -> COLORREF {
    let host = unsafe { host_ref(this) };
    let dark = host.is_dark.load(Ordering::Relaxed);
    let rgb = |r: u32, g: u32, b: u32| COLORREF(r | (g << 8) | (b << 16));
    if nindex == COLOR_WINDOWTEXT {
        if dark {
            rgb(245, 247, 250)
        } else {
            rgb(24, 26, 30)
        }
    } else if nindex == COLOR_HIGHLIGHT {
        if dark {
            rgb(56, 118, 226)
        } else {
            rgb(42, 92, 184)
        }
    } else if nindex == COLOR_HIGHLIGHTTEXT {
        rgb(255, 255, 255)
    } else if nindex == COLOR_WINDOW {
        if dark {
            rgb(28, 30, 34)
        } else {
            rgb(250, 250, 252)
        }
    } else {
        unsafe { COLORREF(GetSysColor(nindex)) }
    }
}

unsafe extern "system" fn th_get_back_style(_this: *mut c_void, pstyle: *mut TXTBACKSTYLE) -> HRESULT {
    if pstyle.is_null() {
        return E_POINTER;
    }
    unsafe {
        *pstyle = TXTBACK_TRANSPARENT;
    }
    S_OK
}

unsafe extern "system" fn th_get_max_length(this: *mut c_void, plength: *mut u32) -> HRESULT {
    if plength.is_null() {
        return E_POINTER;
    }
    let host = unsafe { host_ref(this) };
    let max_len = match host.kind {
        EditKind::SingleLineSearch { max_chars } => max_chars,
        EditKind::MultiLineTodo => 1024,
    };
    unsafe {
        *plength = max_len;
    }
    S_OK
}

unsafe extern "system" fn th_get_scroll_bars(this: *mut c_void, pdwscrollbar: *mut u32) -> HRESULT {
    if pdwscrollbar.is_null() {
        return E_POINTER;
    }
    let host = unsafe { host_ref(this) };
    let sb = match host.kind {
        EditKind::SingleLineSearch { .. } => ES_AUTOHSCROLL as u32,
        EditKind::MultiLineTodo => ES_AUTOVSCROLL as u32,
    };
    unsafe {
        *pdwscrollbar = sb;
    }
    S_OK
}

unsafe extern "system" fn th_get_password_char(_this: *mut c_void, pch: *mut i8) -> HRESULT {
    if !pch.is_null() {
        // Unicode 宿主下 msftedit 传入的是 WCHAR* (2 字节)，必须写满 u16 防止高字节未初始化
        unsafe {
            ptr::write_unaligned(pch.cast::<u16>(), 0u16);
        }
    }
    S_FALSE
}

unsafe extern "system" fn th_get_accelerator_pos(_this: *mut c_void, pcp: *mut i32) -> HRESULT {
    if !pcp.is_null() {
        unsafe {
            *pcp = -1;
        }
    }
    S_OK
}

unsafe extern "system" fn th_get_extent(this: *mut c_void, lpextent: *mut SIZE) -> HRESULT {
    if lpextent.is_null() {
        return E_POINTER;
    }
    let host = unsafe { host_ref(this) };
    let rc = host.rect_px.get();
    let w_px = (rc.right - rc.left).max(1);
    let h_px = (rc.bottom - rc.top).max(1);
    let dc_dpi = (system_dc_dpi() as i64).max(96);
    unsafe {
        (*lpextent).cx = ((i64::from(w_px) * 2540) / dc_dpi) as i32;
        (*lpextent).cy = ((i64::from(h_px) * 2540) / dc_dpi) as i32;
    }
    S_OK
}

unsafe extern "system" fn th_on_char_format_change(_this: *mut c_void, _pcf: *const CHARFORMATW) -> HRESULT {
    S_OK
}

unsafe extern "system" fn th_on_para_format_change(_this: *mut c_void, _ppf: *const PARAFORMAT) -> HRESULT {
    S_OK
}

unsafe extern "system" fn th_get_property_bits(
    this: *mut c_void,
    dwmask: u32,
    pdwbits: *mut u32,
) -> HRESULT {
    if pdwbits.is_null() {
        return E_POINTER;
    }
    let host = unsafe { host_ref(this) };
    unsafe {
        *pdwbits = host.property_bits() & dwmask;
    }
    S_OK
}

unsafe extern "system" fn th_notify(this: *mut c_void, inotify: u32, _pv: *mut c_void) -> HRESULT {
    let host = unsafe { host_ref(this) };
    if inotify == EN_CHANGE {
        host.text_changed.store(true, Ordering::Relaxed);
    }
    host.needs_redraw.store(true, Ordering::Relaxed);
    S_OK
}

unsafe extern "system" fn th_imm_get_context(this: *mut c_void) -> HIMC {
    let host = unsafe { host_ref(this) };
    let hwnd = host.hwnd.get();
    if hwnd.0.is_null() {
        HIMC::default()
    } else {
        unsafe { ImmGetContext(hwnd) }
    }
}

unsafe extern "system" fn th_imm_release_context(this: *mut c_void, himc: HIMC) {
    let host = unsafe { host_ref(this) };
    let hwnd = host.hwnd.get();
    if !hwnd.0.is_null() && !himc.0.is_null() {
        unsafe {
            let _ = ImmReleaseContext(hwnd, himc);
        }
    }
}

unsafe extern "system" fn th_get_selection_bar_width(
    _this: *mut c_void,
    lselbarwidth: *mut i32,
) -> HRESULT {
    if !lselbarwidth.is_null() {
        unsafe {
            *lselbarwidth = 0;
        }
    }
    S_OK
}

unsafe extern "system" fn th2_is_double_click_pending(_this: *mut c_void) -> BOOL {
    BOOL(0)
}

unsafe extern "system" fn th2_get_window(this: *mut c_void, phwnd: *mut HWND) -> HRESULT {
    if phwnd.is_null() {
        return E_POINTER;
    }
    let host = unsafe { host_ref(this) };
    unsafe {
        *phwnd = host.hwnd.get();
    }
    S_OK
}

unsafe extern "system" fn th2_set_foreground_window(_this: *mut c_void) -> HRESULT {
    S_OK
}

unsafe extern "system" fn th2_get_palette(_this: *mut c_void) -> HPALETTE {
    HPALETTE::default()
}

unsafe extern "system" fn th2_get_east_asian_flags(
    _this: *mut c_void,
    pflags: *mut i32,
) -> HRESULT {
    if !pflags.is_null() {
        unsafe {
            *pflags = 0;
        }
    }
    S_OK
}

unsafe extern "system" fn th2_set_cursor2(
    _this: *mut c_void,
    hcur: HCURSOR,
    btext: BOOL,
) -> HCURSOR {
    let resolved = if !hcur.0.is_null() {
        hcur
    } else if btext.as_bool() {
        unsafe { LoadCursorW(None, IDC_IBEAM).unwrap_or_default() }
    } else {
        HCURSOR::default()
    };
    if !resolved.0.is_null() {
        unsafe { SetCursor(Some(resolved)) }
    } else {
        HCURSOR::default()
    }
}

unsafe extern "system" fn th2_free_text_services_notification(_this: *mut c_void) {}

unsafe extern "system" fn th2_get_edit_style(
    _this: *mut c_void,
    _dwitem: u32,
    pdwdata: *mut u32,
) -> HRESULT {
    if !pdwdata.is_null() {
        unsafe {
            *pdwdata = 0;
        }
    }
    S_OK
}

unsafe extern "system" fn th2_get_window_styles(
    this: *mut c_void,
    pdwstyle: *mut u32,
    pdwexstyle: *mut u32,
) -> HRESULT {
    let host = unsafe { host_ref(this) };
    let hwnd = host.hwnd.get();
    unsafe {
        if !pdwstyle.is_null() {
            *pdwstyle = if hwnd.0.is_null() {
                0
            } else {
                GetWindowLongW(hwnd, GWL_STYLE) as u32
            };
        }
        if !pdwexstyle.is_null() {
            *pdwexstyle = if hwnd.0.is_null() {
                0
            } else {
                GetWindowLongW(hwnd, GWL_EXSTYLE) as u32
            };
        }
    }
    S_OK
}

unsafe extern "system" fn th2_show_drop_caret(
    _this: *mut c_void,
    _fshow: BOOL,
    _hdc: HDC,
    _prc: *mut RECT,
) -> HRESULT {
    S_OK
}

unsafe extern "system" fn th2_destroy_caret(this: *mut c_void) -> HRESULT {
    let host = unsafe { host_ref(this) };
    host.needs_redraw.store(true, Ordering::Relaxed);
    let hwnd = host.hwnd.get();
    if !hwnd.0.is_null() {
        unsafe {
            let _ = DestroyCaret();
        }
    }
    S_OK
}

unsafe extern "system" fn th2_get_horz_extent(_this: *mut c_void, _plhorzextent: *mut i32) -> HRESULT {
    E_NOTIMPL
}

static CACHED_SYS_DC_DPI: OnceLock<f32> = OnceLock::new();

pub fn system_dc_dpi() -> f32 {
    *CACHED_SYS_DC_DPI.get_or_init(|| unsafe {
        let hdc = GetDC(None);
        let dy = GetDeviceCaps(Some(hdc), LOGPIXELSY).max(96) as f32;
        let _ = ReleaseDC(None, hdc);
        dy
    })
}

fn build_char_format(font_dip: f32, weight: u16, is_dark: bool, window_dpi: u32) -> CHARFORMAT2W {
    let dc_dpi = system_dc_dpi();
    let y_height = ((font_dip * 15.0 * (window_dpi.max(96) as f32)) / dc_dpi).round() as i32;

    let mut face = [0u16; 32];
    for (dst, src) in face.iter_mut().zip("Microsoft YaHei UI".encode_utf16()) {
        *dst = src;
    }
    let text_col = if is_dark {
        COLORREF(245 | (247 << 8) | (250 << 16))
    } else {
        COLORREF(24 | (26 << 8) | (30 << 16))
    };

    CHARFORMAT2W {
        Base: CHARFORMATW {
            cbSize: size_of::<CHARFORMAT2W>() as u32,
            dwMask: CFM_FACE | CFM_SIZE | CFM_COLOR | CFM_CHARSET | CFM_WEIGHT,
            dwEffects: Default::default(),
            yHeight: y_height,
            yOffset: 0,
            crTextColor: text_col,
            bCharSet: FONT_CHARSET(DEFAULT_CHARSET.0),
            bPitchAndFamily: DEFAULT_PITCH.0 | FF_SWISS.0,
            szFaceName: face,
        },
        wWeight: weight,
        lcid: 0x0804,
        ..Default::default()
    }
}

fn build_para_format() -> PARAFORMAT {
    PARAFORMAT {
        cbSize: size_of::<PARAFORMAT>() as u32,
        dwMask: PFM_ALIGNMENT,
        wAlignment: PFA_LEFT,
        ..Default::default()
    }
}

/// 计算单行输入框在物理像素下的垂直居中内部文本区域（与 `Microsoft YaHei UI` 单行实测行高对齐）。
pub fn compute_single_line_centered_rect_px(
    frame_x_dip: f32,
    frame_y_dip: f32,
    frame_w_dip: f32,
    frame_h_dip: f32,
    font_dip: f32,
    pad_x_dip: f32,
    scale: f32,
) -> RECT {
    let frame_l = (frame_x_dip * scale).round() as i32;
    let frame_t = (frame_y_dip * scale).round() as i32;
    let frame_r = ((frame_x_dip + frame_w_dip) * scale).round() as i32;
    let frame_b = ((frame_y_dip + frame_h_dip) * scale).round() as i32;
    let frame_h_px = (frame_b - frame_t).max(1);
    let line_px = (font_dip * 1.275 * scale).round().max(12.0) as i32;
    let pad_x = (pad_x_dip * scale).round() as i32;
    let min_pad_y = (2.0 * scale).round() as i32;
    let top_pad = ((frame_h_px - line_px) / 2).max(min_pad_y);
    let top = frame_t + top_pad;
    let bottom = (frame_b - top_pad).max(top + line_px).min(frame_b - 1).max(top + 1);
    RECT {
        left: frame_l + pad_x,
        top,
        right: (frame_r - pad_x).max(frame_l + pad_x + 10),
        bottom,
    }
}

/// 正式版无窗口 `Msftedit` 富文本输入框。
pub struct WindowlessRichEdit {
    host_ptr: *mut NativeTextHost,
    its2: Option<ITextServices2>,
    font_dip: f32,
    font_weight: u16,
    is_focused: bool,
    ime_composing: bool,
}

impl WindowlessRichEdit {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        hwnd: HWND,
        kind: EditKind,
        timer_base: usize,
        rect_px: RECT,
        dpi: u32,
        font_dip: f32,
        font_weight: u16,
        is_dark: bool,
    ) -> Result<Self> {
        let api = get_msftedit()?;

        let host_box = Box::new(NativeTextHost {
            vtbl: &NATIVE_TEXT_HOST_VTBL,
            ref_count: AtomicU32::new(1),
            iid_host: api.iid_host,
            iid_host2: api.iid_host2,
            hwnd: Cell::new(hwnd),
            timer_base,
            kind,
            rect_px: Cell::new(rect_px),
            dpi: Cell::new(dpi.max(96)),
            is_dark: AtomicBool::new(is_dark),
            char_fmt: Cell::new(build_char_format(font_dip, font_weight, is_dark, dpi)),
            para_fmt: Cell::new(build_para_format()),
            caret_x: AtomicI32::new(rect_px.left),
            caret_y: AtomicI32::new(rect_px.top),
            caret_w: AtomicI32::new(1),
            caret_h: AtomicI32::new(
                ((font_dip * 1.28) * (dpi.max(96) as f32 / 96.0))
                    .round()
                    .max(12.0) as i32,
            ),
            caret_flags: AtomicI32::new(0),
            last_caret_touch_ms: Cell::new(Instant::now()),
            has_capture: AtomicBool::new(false),
            needs_redraw: AtomicBool::new(true),
            text_changed: AtomicBool::new(false),
        });
        let host_ptr = Box::into_raw(host_box);

        // RAII 守卫确保初始化任何步骤失败（含 OnTxPropertyBitsChange?）都必定释放 host_ptr，杜绝内存泄漏
        struct HostInitGuard(*mut NativeTextHost);
        impl Drop for HostInitGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        let _ = th_release(self.0 as *mut c_void);
                    }
                }
            }
        }
        let mut host_guard = HostInitGuard(host_ptr);

        unsafe {
            let mut unk_raw: *mut c_void = ptr::null_mut();
            let hr = (api.create_fn)(ptr::null_mut(), host_ptr as *mut c_void, &mut unk_raw);
            if hr.is_err() || unk_raw.is_null() {
                return Err(Error::from(hr));
            }
            let unk = IUnknown::from_raw(unk_raw);

            let mut its2_raw: *mut c_void = ptr::null_mut();
            let qhr = unk.query(&api.iid_its2, &mut its2_raw);
            if qhr.is_err() || its2_raw.is_null() {
                return Err(Error::from(qhr));
            }
            let its2 = ITextServices2::from_raw(its2_raw);
            drop(unk);

            let bits = (*host_ptr).property_bits();
            its2.OnTxPropertyBitsChange(bits, bits)?;

            let mut lres = LRESULT(0);
            let ses_flags = (SES_LOGICALCARET | SES_XLTCRCRLFTOCR) as usize;
            let _ = its2.TxSendMessage(
                EM_SETEDITSTYLE,
                WPARAM(ses_flags),
                LPARAM(ses_flags as isize),
                &mut lres,
            );
            let _ = its2.TxSendMessage(EM_SETEDITSTYLEEX, WPARAM(0), LPARAM(0), &mut lres);

            let lang_opts = (IMF_UIFONTS | IMF_AUTOFONT | IMF_DUALFONT) as isize;
            let _ = its2.TxSendMessage(EM_SETLANGOPTIONS, WPARAM(0), LPARAM(lang_opts), &mut lres);

            let ev_mask = (ENM_CHANGE | ENM_SELCHANGE | ENM_IMECHANGE | ENM_REQUESTRESIZE) as isize;
            let _ = its2.TxSendMessage(EM_SETEVENTMASK, WPARAM(0), LPARAM(ev_mask), &mut lres);

            let max_len = match kind {
                EditKind::SingleLineSearch { max_chars } => max_chars as isize,
                EditKind::MultiLineTodo => 1024,
            };
            let _ = its2.TxSendMessage(EM_EXLIMITTEXT, WPARAM(0), LPARAM(max_len), &mut lres);

            let mut rc = rect_px;
            let _ = its2.OnTxInPlaceActivate(&mut rc);
            let _ = its2.OnTxPropertyBitsChange(
                TXTBIT_CHARFORMATCHANGE
                    | TXTBIT_PARAFORMATCHANGE
                    | TXTBIT_CLIENTRECTCHANGE
                    | TXTBIT_MAXLENGTHCHANGE,
                TXTBIT_CHARFORMATCHANGE
                    | TXTBIT_PARAFORMATCHANGE
                    | TXTBIT_CLIENTRECTCHANGE
                    | TXTBIT_MAXLENGTHCHANGE,
            );

            // 初始化成功，移交所有权给 Self
            host_guard.0 = ptr::null_mut();
            Ok(Self {
                host_ptr,
                its2: Some(its2),
                font_dip,
                font_weight,
                is_focused: false,
                ime_composing: false,
            })
        }
    }

    fn host(&self) -> &NativeTextHost {
        unsafe { &*self.host_ptr }
    }

    fn its2(&self) -> &ITextServices2 {
        self.its2.as_ref().expect("ITextServices2 alive")
    }

    pub fn rect_px(&self) -> RECT {
        self.host().rect_px.get()
    }

    pub fn has_capture(&self) -> bool {
        self.host().has_capture.load(Ordering::Relaxed)
    }

    pub fn is_focused(&self) -> bool {
        self.is_focused
    }

    pub fn is_ime_composing(&self) -> bool {
        if self.ime_composing {
            return true;
        }
        let hwnd = self.host().hwnd.get();
        if hwnd.0.is_null() || !self.is_focused {
            return false;
        }
        unsafe {
            let himc = ImmGetContext(hwnd);
            if himc.0.is_null() {
                return false;
            }
            let bytes = ImmGetCompositionStringW(himc, GCS_COMPSTR, None, 0);
            let _ = ImmReleaseContext(hwnd, himc);
            bytes > 0
        }
    }

    pub fn caret_info_px(&self) -> (i32, i32, i32, i32) {
        let h = self.host();
        let x = h.caret_x.load(Ordering::Relaxed);
        let y = h.caret_y.load(Ordering::Relaxed);
        let w = h.caret_w.load(Ordering::Relaxed);
        let ch = h.caret_h.load(Ordering::Relaxed);
        (x, y, w, ch)
    }

    pub fn take_needs_redraw(&self) -> bool {
        self.host().needs_redraw.swap(false, Ordering::Relaxed)
    }

    pub fn take_text_changed(&self) -> bool {
        self.host().text_changed.swap(false, Ordering::Relaxed)
    }

    pub fn set_bounds_and_theme(&mut self, rect_px: RECT, dpi: u32, is_dark: bool) {
        let h = self.host();
        let old_rc = h.rect_px.get();
        let old_dpi = h.dpi.get();
        let old_dark = h.is_dark.swap(is_dark, Ordering::Relaxed);

        h.rect_px.set(rect_px);
        h.dpi.set(dpi.max(96));

        let mut mask = 0u32;
        if old_rc != rect_px {
            mask |= TXTBIT_CLIENTRECTCHANGE;
        }
        if old_dpi != dpi.max(96) || old_dark != is_dark {
            h.char_fmt
                .set(build_char_format(self.font_dip, self.font_weight, is_dark, dpi));
            mask |= TXTBIT_CHARFORMATCHANGE;
        }
        if mask != 0 {
            unsafe {
                let _ = self.its2().OnTxPropertyBitsChange(mask, mask);
            }
            h.needs_redraw.store(true, Ordering::Relaxed);
        }
    }

    /// 动态调整输入框内容字号（DIP），并通知无窗口富文本重新排版与重绘。
    pub fn set_font_dip(&mut self, font_dip: f32) {
        if (self.font_dip - font_dip).abs() < 0.05 {
            return;
        }
        self.font_dip = font_dip;
        let h = self.host();
        let dpi = h.dpi.get().max(96);
        let is_dark = h.is_dark.load(Ordering::Relaxed);
        h.char_fmt
            .set(build_char_format(font_dip, self.font_weight, is_dark, dpi));
        h.caret_h.store(
            ((font_dip * 1.40) * (dpi as f32 / 96.0)).round().max(14.0) as i32,
            Ordering::Relaxed,
        );
        unsafe {
            let _ = self
                .its2()
                .OnTxPropertyBitsChange(TXTBIT_CHARFORMATCHANGE, TXTBIT_CHARFORMATCHANGE);
        }
        h.needs_redraw.store(true, Ordering::Relaxed);
    }

    pub fn set_focus(&mut self, focused: bool) {
        if self.is_focused == focused {
            return;
        }
        self.is_focused = focused;
        let hwnd = self.host().hwnd.get();
        unsafe {
            let mut lres = LRESULT(0);
            if focused {
                if !hwnd.0.is_null() {
                    let _ = ImmAssociateContextEx(hwnd, HIMC::default(), IACE_DEFAULT);
                }
                let _ = self.its2().OnTxUIActivate();
                let _ = self
                    .its2()
                    .TxSendMessage(WM_SETFOCUS, WPARAM(0), LPARAM(0), &mut lres);
                self.host().last_caret_touch_ms.set(Instant::now());
                let (cx, cy, _, _) = self.caret_info_px();
                self.host().sync_ime_candidate_rect(cx, cy);
            } else {
                self.ime_composing = false;
                let _ = self
                    .its2()
                    .TxSendMessage(WM_KILLFOCUS, WPARAM(0), LPARAM(0), &mut lres);
                let _ = self.its2().OnTxUIDeactivate();
            }
        }
        self.host().needs_redraw.store(true, Ordering::Relaxed);
    }

    pub fn get_text(&self) -> String {
        unsafe {
            let mut bstr = BSTR::new();
            if self.its2().TxGetText(&mut bstr).is_err() {
                return String::new();
            }
            let s = bstr.to_string();
            s.replace("\r\n", "\n")
                .replace(['\r', '\u{000B}'], "\n")
                .replace('\n', "\r\n")
        }
    }

    pub fn set_text(&mut self, text: &str, clear_undo: bool) {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = self.its2().TxSetText(PCWSTR(wide.as_ptr()));
            if clear_undo {
                let mut lres = LRESULT(0);
                let _ = self
                    .its2()
                    .TxSendMessage(EM_EMPTYUNDOBUFFER, WPARAM(0), LPARAM(0), &mut lres);
            }
        }
        self.host().text_changed.store(false, Ordering::Relaxed);
        self.host().needs_redraw.store(true, Ordering::Relaxed);
    }

    pub fn get_selection(&self) -> (i32, i32) {
        unsafe {
            let mut cr = CHARRANGE::default();
            let mut lres = LRESULT(0);
            let _ = self.its2().TxSendMessage(
                EM_EXGETSEL,
                WPARAM(0),
                LPARAM(&mut cr as *mut CHARRANGE as isize),
                &mut lres,
            );
            (cr.cpMin, cr.cpMax)
        }
    }

    pub fn set_selection(&self, cp_min: i32, cp_max: i32) {
        unsafe {
            let mut cr = CHARRANGE {
                cpMin: cp_min,
                cpMax: cp_max,
            };
            let mut lres = LRESULT(0);
            let _ = self.its2().TxSendMessage(
                EM_EXSETSEL,
                WPARAM(0),
                LPARAM(&mut cr as *mut CHARRANGE as isize),
                &mut lres,
            );
        }
        self.host().last_caret_touch_ms.set(Instant::now());
        self.host().needs_redraw.store(true, Ordering::Relaxed);
    }

    pub fn select_all(&self) {
        self.set_selection(0, -1);
    }

    /// 多行编辑框 `Shift+Enter` 插入可撤销标准 `\r\n`。
    pub fn insert_newline_undoable(&mut self) {
        let crlf: [u16; 3] = ['\r' as u16, '\n' as u16, 0];
        unsafe {
            let mut lres = LRESULT(0);
            let _ = self.its2().TxSendMessage(
                EM_REPLACESEL,
                WPARAM(1),
                LPARAM(crlf.as_ptr() as isize),
                &mut lres,
            );
        }
        let h = self.host();
        h.last_caret_touch_ms.set(Instant::now());
        h.text_changed.store(true, Ordering::Relaxed);
        h.needs_redraw.store(true, Ordering::Relaxed);
    }

    /// 将外框内边距上的鼠标客户区坐标钳制至 `TxGetClientRect` 内部。
    pub fn clamp_client_lparam(&self, lparam: LPARAM) -> LPARAM {
        let rc = self.rect_px();
        if rc.right <= rc.left + 1 || rc.bottom <= rc.top + 1 {
            return lparam;
        }
        let x = (lparam.0 & 0xFFFF) as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        let cx = x.clamp(rc.left + 1, rc.right - 1);
        let cy = y.clamp(rc.top + 1, rc.bottom - 1);
        LPARAM((((cy as i16 as u16) as isize) << 16) | ((cx as i16 as u16) as isize))
    }

    /// 测量多行控件在指定折行宽度下的自然高度（含软折行，返回前严格恢复原 `rect_px`）。
    pub fn measure_natural_height_px(&self, width_px: i32) -> i32 {
        unsafe {
            let h = self.host();
            let old_rc = h.rect_px.get();
            let cur_w = old_rc.right - old_rc.left;
            let mut modified_rect = false;
            if width_px > 10 && (cur_w - width_px).abs() > 1 {
                h.rect_px.set(RECT {
                    left: old_rc.left,
                    top: old_rc.top,
                    right: old_rc.left + width_px,
                    bottom: old_rc.bottom.max(old_rc.top + 400),
                });
                let _ = self
                    .its2()
                    .OnTxPropertyBitsChange(TXTBIT_CLIENTRECTCHANGE, TXTBIT_CLIENTRECTCHANGE);
                modified_rect = true;
            }

            let mut lres = LRESULT(0);
            let _ = self
                .its2()
                .TxSendMessage(EM_GETLINECOUNT, WPARAM(0), LPARAM(0), &mut lres);
            let visual_lines = (lres.0 as i32).max(1);

            let dc_dpi = system_dc_dpi() as i64;
            let extent = SIZE {
                cx: ((i64::from(width_px.max(10)) * 2540) / dc_dpi.max(96)) as i32,
                cy: i32::MAX / 4,
            };
            let mut out_w = width_px.max(10);
            let mut single_or_hard_h = 0i32;
            let mut ascent = 0i32;
            let _ = self.its2().TxGetNaturalSize2(
                DVASPECT_CONTENT.0,
                HDC::default(),
                HDC::default(),
                ptr::null_mut(),
                TXTNS_FITTOCONTENT2.0 as u32,
                &extent,
                &mut out_w,
                &mut single_or_hard_h,
                &mut ascent,
            );

            // 使用与 Microsoft YaHei UI 实测渲染行高对齐的稳定行高：
            // 单行按 1.275 × font_px 精确取整保证垂直居中误差 <= 1px；
            // 多行按 1.28 × font_px 向上取整，杜绝因 1px 亚像素短缺触发 ES_AUTOVSCROLL 整行下滚
            let scale = h.dpi.get() as f32 / 96.0;
            let by_lines = if visual_lines <= 1 {
                (self.font_dip * 1.275 * scale).round().max(12.0) as i32
            } else {
                (visual_lines as f32 * self.font_dip * 1.28 * scale)
                    .ceil()
                    .max(12.0) as i32
            };

            if modified_rect {
                h.rect_px.set(old_rc);
                let _ = self
                    .its2()
                    .OnTxPropertyBitsChange(TXTBIT_CLIENTRECTCHANGE, TXTBIT_CLIENTRECTCHANGE);
            }

            by_lines.max(single_or_hard_h)
        }
    }

    /// 当内容总高度未超出当前视口时，复位 `ES_AUTOVSCROLL` 残留的垂直滚动偏移，
    /// 并迫使 RichEdit 基于新视口高度重新上报完整光标高度。
    ///
    /// 说明：无窗口且无 `WS_VSCROLL` 的 `Msftedit` 会忽略 `EM_SETSCROLLPOS`，
    /// 通过先将选区移至文档开头 `(0, 0)` 强制归顶，再立即恢复原选区，
    /// 既能在单帧内 100% 归零垂直滚动并刷新光标高度，又不修改文本、不污染撤销栈。
    pub fn reset_scroll_top_and_refresh_caret(&mut self) {
        let (sel_min, sel_max) = self.get_selection();
        if sel_min != 0 || sel_max != 0 {
            self.set_selection(0, 0);
        }
        self.set_selection(sel_min, sel_max);
    }

    pub fn update_cursor_at(&self, client_x_px: i32, client_y_px: i32) -> bool {
        let rc = self.rect_px();
        if client_x_px < rc.left
            || client_x_px > rc.right
            || client_y_px < rc.top
            || client_y_px > rc.bottom
        {
            return false;
        }
        unsafe {
            let mut rc_mut = rc;
            let _ = self.its2().OnTxSetCursor(
                DVASPECT_CONTENT,
                -1,
                ptr::null_mut(),
                ptr::null_mut(),
                HDC::default(),
                HDC::default(),
                &mut rc_mut,
                client_x_px,
                client_y_px,
            );
        }
        true
    }

    pub fn handle_window_message(
        &mut self,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        // 剥离 ISC_SHOWUICOMPOSITIONWINDOW，防止系统浮窗与行内预编辑双显
        let adjusted_lparam = if msg == WM_IME_SETCONTEXT {
            LPARAM(lparam.0 & !(0x8000_0000_u32 as isize))
        } else {
            lparam
        };

        match msg {
            WM_IME_STARTCOMPOSITION => {
                self.ime_composing = true;
                let (cx, cy, _, _) = self.caret_info_px();
                self.host().sync_ime_candidate_rect(cx, cy);
            }
            WM_IME_COMPOSITION => {
                self.ime_composing = true;
                let (cx, cy, _, _) = self.caret_info_px();
                self.host().sync_ime_candidate_rect(cx, cy);
            }
            WM_IME_ENDCOMPOSITION => {
                self.ime_composing = false;
            }
            WM_IME_CHAR | WM_CHAR => {
                self.host().last_caret_touch_ms.set(Instant::now());
            }
            _ => {}
        }

        let is_forwarded = matches!(
            msg,
            WM_KEYDOWN
                | WM_KEYUP
                | WM_SYSKEYDOWN
                | WM_SYSKEYUP
                | WM_CHAR
                | WM_DEADCHAR
                | WM_SYSCHAR
                | WM_UNICHAR
                | WM_LBUTTONDOWN
                | WM_LBUTTONUP
                | WM_LBUTTONDBLCLK
                | WM_RBUTTONDOWN
                | WM_RBUTTONUP
                | WM_MOUSEMOVE
                | WM_MOUSEWHEEL
                | WM_IME_SETCONTEXT
                | WM_IME_STARTCOMPOSITION
                | WM_IME_COMPOSITION
                | WM_IME_ENDCOMPOSITION
                | WM_IME_NOTIFY
                | WM_IME_CHAR
                | WM_IME_CONTROL
                | WM_IME_COMPOSITIONFULL
                | WM_IME_SELECT
                | WM_IME_KEYDOWN
                | WM_IME_KEYUP
                | WM_IME_REQUEST
                | WM_INPUTLANGCHANGEREQUEST
                | WM_INPUTLANGCHANGE
        );

        if !is_forwarded {
            return None;
        }

        unsafe {
            let mut lres = LRESULT(0);
            let its = self.its2();
            let hr = (Interface::vtable(&**its).TxSendMessage)(
                Interface::as_raw(&**its),
                msg,
                wparam,
                adjusted_lparam,
                &mut lres,
            );
            if hr == S_OK {
                Some(lres)
            } else {
                None
            }
        }
    }

    pub fn handle_timer(&mut self, timer_id: usize) -> bool {
        let base = self.host().timer_base;
        if timer_id >= base && timer_id < base + 0x0FFF {
            let orig_id = timer_id - base;
            unsafe {
                let mut lres = LRESULT(0);
                let _ = self
                    .its2()
                    .TxSendMessage(WM_TIMER, WPARAM(orig_id), LPARAM(0), &mut lres);
            }
            true
        } else {
            false
        }
    }

    pub fn draw_d2d(&self, d2d_ctx: &ID2D1DeviceContext, caret_color: D2D1_COLOR_F) {
        let rc = self.rect_px();
        if rc.right <= rc.left || rc.bottom <= rc.top {
            return;
        }

        unsafe {
            let mut old_dpi_x = 96.0f32;
            let mut old_dpi_y = 96.0f32;
            d2d_ctx.GetDpi(&mut old_dpi_x, &mut old_dpi_y);
            let mut old_transform = windows_numerics::Matrix3x2::identity();
            d2d_ctx.GetTransform(&mut old_transform);

            let sx = old_dpi_x / 96.0;
            let sy = old_dpi_y / 96.0;
            let px_transform = windows_numerics::Matrix3x2 {
                M11: old_transform.M11,
                M12: old_transform.M12,
                M21: old_transform.M21,
                M22: old_transform.M22,
                M31: old_transform.M31 * sx,
                M32: old_transform.M32 * sy,
            };

            let dc_dpi = system_dc_dpi().max(96.0);
            let to_dc_dip = 96.0 / dc_dpi;
            let dc_transform = windows_numerics::Matrix3x2 {
                M11: old_transform.M11,
                M12: old_transform.M12,
                M21: old_transform.M21,
                M22: old_transform.M22,
                M31: old_transform.M31 * (old_dpi_x / dc_dpi),
                M32: old_transform.M32 * (old_dpi_y / dc_dpi),
            };

            d2d_ctx.SetDpi(dc_dpi, dc_dpi);
            d2d_ctx.SetTransform(&dc_transform);

            let clip_dc_dip = D2D_RECT_F {
                left: rc.left as f32 * to_dc_dip,
                top: rc.top as f32 * to_dc_dip,
                right: rc.right as f32 * to_dc_dip,
                bottom: rc.bottom as f32 * to_dc_dip,
            };
            d2d_ctx.PushAxisAlignedClip(&clip_dc_dip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

            let mut bounds = RECTL {
                left: rc.left,
                top: rc.top,
                right: rc.right,
                bottom: rc.bottom,
            };
            let view_id = if self.is_focused {
                TXTVIEW_ACTIVE.0
            } else {
                TXTVIEW_INACTIVE.0
            };
            let rt: &ID2D1RenderTarget = d2d_ctx;
            let _ = self.its2().TxDrawD2D(rt, &mut bounds, ptr::null_mut(), view_id);
            d2d_ctx.PopAxisAlignedClip();

            if self.is_focused {
                let (cx, cy, cw, ch) = self.caret_info_px();
                let flags = self.host().caret_flags.load(Ordering::Relaxed);
                let has_selection = (flags & CARET_NULL.0) != 0;

                if !has_selection && self.should_paint_caret() {
                    d2d_ctx.SetDpi(96.0, 96.0);
                    d2d_ctx.SetTransform(&px_transform);
                    let clip_px = D2D_RECT_F {
                        left: rc.left as f32,
                        top: rc.top as f32,
                        right: rc.right as f32,
                        bottom: rc.bottom as f32,
                    };
                    d2d_ctx.PushAxisAlignedClip(&clip_px, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

                    let caret_w_px = (cw as f32).max((sx * 1.5).round().max(1.0));
                    let inset_y = (1.0 * sy).round().max(1.0);
                    let x0 = (cx as f32)
                        .clamp(rc.left as f32, (rc.right as f32 - caret_w_px).max(rc.left as f32));
                    let y0 = (cy as f32 + inset_y).max(rc.top as f32);
                    let y1 = (cy as f32 + ch as f32 - inset_y).min(rc.bottom as f32);
                    if y1 > y0
                        && let Ok(brush) = d2d_ctx.CreateSolidColorBrush(&caret_color, None)
                    {
                        let r = caret_w_px * 0.5;
                        d2d_ctx.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: x0,
                                    top: y0,
                                    right: x0 + caret_w_px,
                                    bottom: y1,
                                },
                                radiusX: r,
                                radiusY: r,
                            },
                            &brush,
                        );
                    }
                    d2d_ctx.PopAxisAlignedClip();
                }
            }

            d2d_ctx.SetTransform(&old_transform);
            d2d_ctx.SetDpi(old_dpi_x, old_dpi_y);
        }
    }

    fn should_paint_caret(&self) -> bool {
        let elapsed = self.host().last_caret_touch_ms.get().elapsed();
        if elapsed < Duration::from_millis(450) {
            return true;
        }
        let blink_ms = unsafe { GetCaretBlinkTime() };
        if blink_ms == u32::MAX || blink_ms == 0 {
            return true;
        }
        let period = (u64::from(blink_ms)).clamp(250, 1200) * 2;
        (elapsed.as_millis() as u64 % period) < (period / 2)
    }
}

impl Drop for WindowlessRichEdit {
    fn drop(&mut self) {
        unsafe {
            if let Some(its2) = self.its2.take() {
                if self.is_focused {
                    let _ = its2.OnTxUIDeactivate();
                }
                let _ = its2.OnTxInPlaceDeactivate();
                drop(its2);
            }
            let _ = th_release(self.host_ptr as *mut c_void);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct2D::Common::{
        D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
    };
    use windows::Win32::Graphics::Direct2D::{
        D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_BITMAP_OPTIONS_TARGET,
        D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
        D2D1_MAP_OPTIONS_READ, D2D1CreateFactory, ID2D1DeviceContext, ID2D1Factory1,
    };
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};

    #[test]
    fn warp_144dpi_offscreen_render_and_height_regression() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

            let mut d3d_dev: Option<ID3D11Device> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d_dev),
                None,
                None,
            )
            .expect("WARP D3D11Device 初始化失败");
            let dxgi_dev: IDXGIDevice = d3d_dev.unwrap().cast().unwrap();
            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
            let d2d_dev = d2d_factory.CreateDevice(&dxgi_dev).unwrap();
            let d2d_ctx: ID2D1DeviceContext = d2d_dev
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .unwrap();

            let target_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                ..Default::default()
            };
            let target_bmp = d2d_ctx
                .CreateBitmap(D2D_SIZE_U { width: 300, height: 120 }, None, 0, &target_props)
                .unwrap();
            d2d_ctx.SetTarget(&target_bmp);
            d2d_ctx.SetDpi(144.0, 144.0);

            let test_hwnd = CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("winkit_t03_rich_input_test"),
                WS_POPUP,
                0,
                0,
                300,
                120,
                None,
                None,
                None,
                None,
            )
            .expect("测试宿主 HWND 创建失败");

            let box_px = RECT {
                left: 24,
                top: 15,
                right: 276,
                bottom: 105,
            };
            let mut edit = WindowlessRichEdit::new(
                test_hwnd,
                EditKind::MultiLineTodo,
                0x5000,
                box_px,
                144,
                12.5,
                400,
                true,
            )
            .expect("WindowlessRichEdit 创建失败");

            edit.set_text("金泰你怎么样", true);
            let unfocused_h = edit.measure_natural_height_px(box_px.right - box_px.left);
            assert!(
                (20..=34).contains(&unfocused_h),
                "144 DPI 未聚焦单行高度应紧致落在 20..=34px，实测: {unfocused_h}"
            );

            edit.set_focus(true);
            let single_h = edit.measure_natural_height_px(box_px.right - box_px.left);
            assert!((20..=34).contains(&single_h));

            edit.set_text("中文输入法合成与自动折行实测验证第一行内容测试", true);
            let nat_h = edit.measure_natural_height_px(box_px.right - box_px.left);
            assert!(nat_h >= single_h * 2 - 4 && nat_h >= 44);

            let _ = edit.measure_natural_height_px(180);
            assert_eq!(edit.rect_px(), box_px);

            edit.set_text("第一行", true);
            edit.set_selection(3, 3);
            edit.insert_newline_undoable();
            assert_eq!(edit.get_text(), "第一行\r\n");

            edit.set_text("中文输入法合成与自动折行实测验证第一行内容测试", true);
            edit.select_all();

            d2d_ctx.BeginDraw();
            d2d_ctx.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
            edit.draw_d2d(
                &d2d_ctx,
                D2D1_COLOR_F {
                    r: 0.38,
                    g: 0.65,
                    b: 0.98,
                    a: 1.0,
                },
            );
            d2d_ctx.EndDraw(None, None).expect("TxDrawD2D EndDraw 失败");

            let cpu_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let cpu_bmp = d2d_ctx
                .CreateBitmap(D2D_SIZE_U { width: 300, height: 120 }, None, 0, &cpu_props)
                .unwrap();
            cpu_bmp.CopyFromBitmap(None, &target_bmp, None).unwrap();
            let mapped = cpu_bmp.Map(D2D1_MAP_OPTIONS_READ).unwrap();
            let mut non_zero = 0usize;
            let mut min_x = 300usize;
            let mut max_x = 0usize;
            for y in 0..120usize {
                let row = std::slice::from_raw_parts(
                    mapped.bits.add(y * mapped.pitch as usize),
                    300 * 4,
                );
                for x in 0..300usize {
                    if row[x * 4 + 3] > 0 {
                        non_zero += 1;
                        min_x = min_x.min(x);
                        max_x = max_x.max(x);
                    }
                }
            }
            cpu_bmp.Unmap().unwrap();

            assert!(non_zero > 200);
            assert!(min_x >= box_px.left as usize && max_x <= box_px.right as usize);
            assert!(max_x > (box_px.left + 180) as usize);

            drop(edit);
            let _ = DestroyWindow(test_hwnd);
        }
    }

    #[test]
    fn todo_edit_caret_centering_and_multiline_scroll_reset_regression() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

            for dpi in [96u32, 120u32, 144u32, 192u32] {
                let scale = dpi as f32 / 96.0;
                let frame_w_dip = 260.0f32 - 32.0;
                let pad_x = (10.0 * scale).round() as i32;
                let pad_top = (7.0 * scale).round() as i32;
                let pad_bot = (7.0 * scale).floor() as i32;
                let frame_t = (42.0 * scale).round() as i32;
                let frame_l = (16.0 * scale).round() as i32;
                let frame_r = ((16.0 + frame_w_dip) * scale).round() as i32;
                let inner_w = frame_r - frame_l - pad_x * 2;
                let font_dip = 13.0f32;
                let min_inner = (font_dip * 1.28).max(16.0);

                let test_hwnd = CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    w!("winkit_todo_edit_regression"),
                    WS_POPUP,
                    0,
                    0,
                    (260.0 * scale).round() as i32,
                    (400.0 * scale).round() as i32,
                    None,
                    None,
                    None,
                    None,
                )
                .expect("测试宿主 HWND 创建失败");

                let init_inner = RECT {
                    left: frame_l + pad_x,
                    top: frame_t + pad_top,
                    right: frame_r - pad_x,
                    bottom: frame_t + pad_top + ((min_inner * scale).round() as i32),
                };
                let mut edit = WindowlessRichEdit::new(
                    test_hwnd,
                    EditKind::MultiLineTodo,
                    0x5400,
                    init_inner,
                    dpi,
                    font_dip,
                    400,
                    false,
                )
                .expect("WindowlessRichEdit 创建失败");

                // 1. 新打开空文本：光标在输入框内上下对称居中（误差 <= 1px）
                let nat_px = edit.measure_natural_height_px(inner_w);
                let frame_b =
                    ((42.0 + (nat_px as f32 / scale).max(min_inner) + 14.0) * scale).round() as i32;
                let inner = RECT {
                    left: frame_l + pad_x,
                    top: frame_t + pad_top,
                    right: frame_r - pad_x,
                    bottom: frame_b - pad_bot,
                };
                edit.set_bounds_and_theme(inner, dpi, false);
                edit.set_focus(true);
                edit.reset_scroll_top_and_refresh_caret();

                let (_, cy, _, ch) = edit.caret_info_px();
                let inset_y = (1.0 * scale).round().max(1.0) as i32;
                let y0 = (cy + inset_y).max(inner.top);
                let y1 = (cy + ch - inset_y).min(inner.bottom);
                let top_gap = y0 - frame_t;
                let bot_gap = frame_b - y1;
                assert!(
                    (bot_gap - top_gap).abs() <= 1,
                    "DPI={dpi} 空文本光标未垂直居中: top_gap={top_gap}px, bot_gap={bot_gap}px, ch={ch}, nat_px={nat_px}"
                );

                // 2. 连续按 10 次换行并逐步扩容：首行不被滚出、光标不缩成短棍、底部无多余空白
                let min_expected_caret_h = (font_dip * 1.2 * scale).floor() as i32;
                for step in 1..=10 {
                    edit.insert_newline_undoable();
                    let nat = edit.measure_natural_height_px(inner_w);
                    let fb = ((42.0 + (nat as f32 / scale).max(min_inner) + 14.0) * scale).round()
                        as i32;
                    let rc = RECT {
                        left: frame_l + pad_x,
                        top: frame_t + pad_top,
                        right: frame_r - pad_x,
                        bottom: fb - pad_bot,
                    };
                    edit.set_bounds_and_theme(rc, dpi, false);
                    edit.reset_scroll_top_and_refresh_caret();

                    let (_, cy_n, _, ch_n) = edit.caret_info_px();
                    assert!(
                        ch_n >= min_expected_caret_h,
                        "DPI={dpi} step={step} 光标被裁短: ch={ch_n} < {min_expected_caret_h}"
                    );
                    let excess_bottom = rc.bottom - (cy_n + ch_n);
                    let max_excess = (3.5 * scale).ceil() as i32;
                    assert!(
                        (-1..=max_excess).contains(&excess_bottom),
                        "DPI={dpi} step={step} 底部存在多余空白或吞首行: excess_bottom={excess_bottom}px (max={max_excess}px), rc=({}..{}), caret=({cy_n}, h={ch_n})",
                        rc.top,
                        rc.bottom
                    );
                }

                drop(edit);
                let _ = DestroyWindow(test_hwnd);
            }
        }
    }

    #[test]
    fn clipboard_search_caret_and_text_centering_regression() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

            // 覆盖 4 档字号的搜索框尺寸与 4 档系统 DPI
            let presets = [
                (116.0f32, 24.0f32, 10.5f32),
                (124.0f32, 26.0f32, 11.5f32),
                (138.0f32, 28.0f32, 13.0f32),
                (152.0f32, 30.0f32, 14.0f32),
            ];
            for dpi in [96u32, 120u32, 144u32, 192u32] {
                let scale = dpi as f32 / 96.0;
                let test_hwnd = CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    w!("winkit_clip_search_regression"),
                    WS_POPUP,
                    0,
                    0,
                    (320.0 * scale).round() as i32,
                    (80.0 * scale).round() as i32,
                    None,
                    None,
                    None,
                    None,
                )
                .expect("测试宿主 HWND 创建失败");

                for (sw, sh, font_dip) in presets {
                    let fx = 80.0f32;
                    let fy = 7.0f32;
                    let frame_t = (fy * scale).round() as i32;
                    let frame_b = ((fy + sh) * scale).round() as i32;
                    let expected_left = ((fx + 8.0) * scale).round() as i32;
                    let inner = compute_single_line_centered_rect_px(fx, fy, sw, sh, font_dip, 8.0, scale);
                    assert_eq!(inner.left, expected_left, "搜索框水平起点应与占位符 8 DIP 精确重合");

                    let mut search = WindowlessRichEdit::new(
                        test_hwnd,
                        EditKind::SingleLineSearch { max_chars: 18 },
                        0x5600,
                        inner,
                        dpi,
                        font_dip,
                        400,
                        true,
                    )
                    .expect("SingleLineSearch 创建失败");
                    search.set_focus(true);
                    search.reset_scroll_top_and_refresh_caret();

                    let (cx, cy, _, ch) = search.caret_info_px();
                    assert!(
                        (cx - expected_left).abs() <= 1,
                        "DPI={dpi} font={font_dip} 空搜索框光标 X 偏离占位符起点: cx={cx}, expected={expected_left}"
                    );
                    let inset_y = (1.0 * scale).round().max(1.0) as i32;
                    let y0 = (cy + inset_y).max(inner.top);
                    let y1 = (cy + ch - inset_y).min(inner.bottom);
                    let top_gap = y0 - frame_t;
                    let bot_gap = frame_b - y1;
                    assert!(
                        (bot_gap - top_gap).abs() <= 2,
                        "DPI={dpi} font={font_dip} 搜索框光标未垂直居中: top_gap={top_gap}px, bot_gap={bot_gap}px, ch={ch}"
                    );
                    drop(search);
                }
                let _ = DestroyWindow(test_hwnd);
            }
        }
    }
}
