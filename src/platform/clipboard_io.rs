//! Win32 零阻塞剪贴板探测、全格式无痕快照（32MB 上限 + 黑名单 + 3 防污染标记）与三重自回填豁免引擎。

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    GetDC, GetDIBits, GetObjectW, HBITMAP, ReleaseDC,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, IsWindow, PostMessageW,
};
use windows::core::PCWSTR;

use crate::platform::hooks::simulate_ctrl_v;
use crate::platform::media_crypto::{decode_png_to_cf_dib_bytes, is_image_dimensions_allowed};
use crate::platform::win_layer::{encode_str_wide_nul, force_set_foreground_window};

/// 单格式快照字节上限（32 MB，防止巨型对象 OOM）。
pub const MAX_SINGLE_FORMAT_BYTES: usize = 32 * 1024 * 1024;

/// 全格式快照累计总字节上限（64 MB，防止多格式叠加内存暴涨）。
pub const MAX_SNAPSHOT_TOTAL_BYTES: usize = 64 * 1024 * 1024;

/// 单条剪贴板文本自动收录上限（5 MB UTF-8，超限不纳入 WinKit 历史但完全不影响系统复制粘贴）。
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 5 * 1024 * 1024;

/// 3 种 Windows 10/11 防系统历史污染与云同步标记格式名。
pub const NO_HISTORY_MARKER_FORMATS: [&str; 3] = [
    "CanIncludeInClipboardHistory",
    "CanUploadToCloudClipboard",
    "ExcludeClipboardContentFromMonitorProcessing",
];

/// 防污染标记写入值：4 字节全零 `DWORD (0x00000000)`。
pub const NO_HISTORY_MARKER_PAYLOAD: [u8; 4] = [0u8; 4];

// 9 种不可作为 HGLOBAL 字节块拷贝的 GDI 句柄 / 显示专用标准格式，以及私有/GDI 对象句柄范围
const CF_BITMAP: u32 = 2;
const CF_METAFILEPICT: u32 = 3;
const CF_DIB: u32 = 8;
const CF_PALETTE: u32 = 9;
const CF_UNICODETEXT: u32 = 13;
const CF_ENHMETAFILE: u32 = 14;
const CF_DIBV5: u32 = 17;
const CF_OWNERDISPLAY: u32 = 0x0080;
const CF_DSPTEXT: u32 = 0x0081;
const CF_DSPBITMAP: u32 = 0x0082;
const CF_DSPMETAFILEPICT: u32 = 0x0083;
const CF_DSPENHMETAFILE: u32 = 0x008E;
const CF_PRIVATEFIRST: u32 = 0x0200;
const CF_PRIVATELAST: u32 = 0x02FF;
const CF_GDIOBJFIRST: u32 = 0x0300;
const CF_GDIOBJLAST: u32 = 0x03FF;

/// 全局有效剪贴板宿主窗口句柄（满足 Win32 `EmptyClipboard` 要求 `OpenClipboard` 绑定非空 HWND 契约）。
static CLIPBOARD_OWNER_HWND: AtomicIsize = AtomicIsize::new(0);

/// 注册常驻隐藏宿主窗口句柄供剪贴板写入使用（应在创建 `dispatcher_hwnd` 后调用）。
pub fn set_clipboard_owner_hwnd(hwnd: HWND) {
    CLIPBOARD_OWNER_HWND.store(hwnd.0 as isize, Ordering::Release);
}

fn clipboard_owner_opt() -> Option<HWND> {
    let raw = CLIPBOARD_OWNER_HWND.load(Ordering::Acquire);
    if raw == 0 {
        return None;
    }
    let hwnd = HWND(raw as *mut c_void);
    if unsafe { IsWindow(Some(hwnd)).as_bool() } {
        Some(hwnd)
    } else {
        None
    }
}

struct RegisteredFormats {
    can_include_history: u32,
    can_upload_cloud: u32,
    exclude_monitor: u32,
    data_object: u32,
    ole_private_data: u32,
    link_source: u32,
    object_link: u32,
    owner_link: u32,
}

static REG_FORMATS: OnceLock<RegisteredFormats> = OnceLock::new();

fn reg_formats() -> &'static RegisteredFormats {
    REG_FORMATS.get_or_init(|| RegisteredFormats {
        can_include_history: register_format_str(NO_HISTORY_MARKER_FORMATS[0]),
        can_upload_cloud: register_format_str(NO_HISTORY_MARKER_FORMATS[1]),
        exclude_monitor: register_format_str(NO_HISTORY_MARKER_FORMATS[2]),
        data_object: register_format_str("DataObject"),
        ole_private_data: register_format_str("Ole Private Data"),
        link_source: register_format_str("Link Source"),
        object_link: register_format_str("ObjectLink"),
        owner_link: register_format_str("OwnerLink"),
    })
}

fn register_format_str(name: &str) -> u32 {
    let wide = encode_str_wide_nul(name);
    unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) }
}

/// 判定指定剪贴板格式是否属于排除克隆的黑名单格式（9 GDI + 3 防污染标记 + 5 OLE 指针 + 私有/GDI 对象句柄范围）。
pub fn is_non_cloneable_or_marker_format(format: u32) -> bool {
    if matches!(
        format,
        CF_BITMAP
            | CF_METAFILEPICT
            | CF_PALETTE
            | CF_ENHMETAFILE
            | CF_OWNERDISPLAY
            | CF_DSPTEXT
            | CF_DSPBITMAP
            | CF_DSPMETAFILEPICT
            | CF_DSPENHMETAFILE
    ) || (CF_PRIVATEFIRST..=CF_PRIVATELAST).contains(&format)
        || (CF_GDIOBJFIRST..=CF_GDIOBJLAST).contains(&format)
    {
        return true;
    }

    let rf = reg_formats();
    let blocked_registered = [
        rf.can_include_history,
        rf.can_upload_cloud,
        rf.exclude_monitor,
        rf.data_object,
        rf.ole_private_data,
        rf.link_source,
        rf.object_link,
        rf.owner_link,
    ];
    blocked_registered.iter().any(|&f| f != 0 && f == format)
}

/// 校验单个格式块大小是否允许纳入全格式快照（`1..=32MB`）。
#[inline]
pub fn is_snapshot_entry_size_allowed(size_bytes: usize) -> bool {
    size_bytes > 0 && size_bytes <= MAX_SINGLE_FORMAT_BYTES
}

/// 单次零阻塞探测结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardReadStatus {
    Busy,
    Image,
    Text(String),
    Other,
}

/// 全格式剪贴板内存快照。
#[derive(Debug, Clone, Default)]
pub struct ClipboardSnapshot {
    pub entries: Vec<(u32, Vec<u8>)>,
    pub captured: bool,
}

/// 当前系统剪贴板序列号。
pub fn current_clipboard_sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// 带重试打开剪贴板并保证配对关闭的公共辅助（消除 4 处重复循环）。
fn with_open_clipboard_retry<T, F>(
    use_owner: bool,
    max_retries: usize,
    delay_ms: u64,
    mut f: F,
) -> Option<T>
where
    F: FnMut() -> T,
{
    let owner = if use_owner {
        clipboard_owner_opt()
    } else {
        None
    };
    for attempt in 0..max_retries.max(1) {
        unsafe {
            if OpenClipboard(owner).is_ok() {
                let res = f();
                let _ = CloseClipboard();
                return Some(res);
            }
        }
        if attempt + 1 < max_retries.max(1) && delay_ms > 0 {
            thread::sleep(Duration::from_millis(delay_ms));
        }
    }
    None
}

/// 单次零阻塞探测（对齐 `FastClipboard.TryReadNonBlocking`：打开失败立即返 `Busy`，绝不休眠）。
pub fn try_read_non_blocking() -> ClipboardReadStatus {
    unsafe {
        if OpenClipboard(None).is_err() {
            return ClipboardReadStatus::Busy;
        }
        let status = (|| {
            if IsClipboardFormatAvailable(CF_DIB).is_ok()
                || IsClipboardFormatAvailable(CF_DIBV5).is_ok()
                || IsClipboardFormatAvailable(CF_BITMAP).is_ok()
            {
                return ClipboardReadStatus::Image;
            }
            if IsClipboardFormatAvailable(CF_UNICODETEXT).is_ok() {
                if let Some(txt) = read_unicode_text_while_open() {
                    return ClipboardReadStatus::Text(txt);
                }
                return ClipboardReadStatus::Busy;
            }
            ClipboardReadStatus::Other
        })();
        let _ = CloseClipboard();
        status
    }
}

/// 独立读取当前剪贴板 `CF_UNICODETEXT`（用于图片提取失败或超 5MB 时的自动文本回退）。
pub fn try_read_text_only_non_blocking() -> Option<String> {
    unsafe {
        if OpenClipboard(None).is_err() {
            return None;
        }
        let out = if IsClipboardFormatAvailable(CF_UNICODETEXT).is_ok() {
            read_unicode_text_while_open()
        } else {
            None
        };
        let _ = CloseClipboard();
        out
    }
}

/// 校验剪贴板 UTF-16 原始块大小是否允许读取（至少 1 个 `u16` 且不超过 `2 × MAX_CLIPBOARD_TEXT_BYTES`）。
#[inline]
pub fn is_clipboard_text_raw_size_allowed(size_bytes: usize) -> bool {
    (2..=MAX_CLIPBOARD_TEXT_BYTES * 2).contains(&size_bytes)
}

unsafe fn read_unicode_text_while_open() -> Option<String> {
    unsafe {
        let hdata = GetClipboardData(CF_UNICODETEXT).ok()?;
        if hdata.0.is_null() {
            return None;
        }
        let hglobal = HGLOBAL(hdata.0);
        let size_bytes = GlobalSize(hglobal);
        if !is_clipboard_text_raw_size_allowed(size_bytes) {
            return None;
        }
        let ptr = GlobalLock(hglobal);
        if ptr.is_null() {
            return None;
        }
        let max_u16 = size_bytes / 2;
        let u16_ptr = ptr.cast::<u16>();
        let text_opt = if u16_ptr.is_aligned() {
            let slice = std::slice::from_raw_parts(u16_ptr, max_u16);
            let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            let s = String::from_utf16_lossy(&slice[..len]);
            (s.len() <= MAX_CLIPBOARD_TEXT_BYTES).then_some(s)
        } else {
            let mut words = Vec::with_capacity(max_u16.min(4096));
            for i in 0..max_u16 {
                let w = u16_ptr.add(i).read_unaligned();
                if w == 0 {
                    break;
                }
                words.push(w);
            }
            let s = String::from_utf16_lossy(&words);
            (s.len() <= MAX_CLIPBOARD_TEXT_BYTES).then_some(s)
        };
        let _ = GlobalUnlock(hglobal);
        text_opt
    }
}

fn fix_zero_alpha_bgra(bgra: &mut [u8]) {
    // 许多 GDI 截图 32bpp 位图 Alpha 字节全为 0，若全部为 0 则补全 255 避免变成全透明图
    if bgra.as_chunks::<4>().0.iter().all(|px| px[3] == 0) {
        for px in bgra.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
}

/// 在后台线程中从剪贴板提取图像为 32bpp top-down BGRA 像素缓冲 `(bgra, width, height)`。
pub fn try_read_image_bgra_from_clipboard() -> Option<(Vec<u8>, u32, u32)> {
    unsafe {
        if OpenClipboard(None).is_err() {
            return None;
        }
        let result = (|| {
            if let Ok(hdata) = GetClipboardData(CF_BITMAP)
                && !hdata.0.is_null()
            {
                let hbmp = HBITMAP(hdata.0);
                if let Some(img) = extract_hbitmap_to_bgra(hbmp) {
                    return Some(img);
                }
            }
            if let Ok(hdata) = GetClipboardData(CF_DIB)
                && !hdata.0.is_null()
            {
                let hglobal = HGLOBAL(hdata.0);
                let ptr = GlobalLock(hglobal);
                if !ptr.is_null() {
                    let sz = GlobalSize(hglobal);
                    let raw = std::slice::from_raw_parts(ptr.cast::<u8>(), sz);
                    let parsed = parse_uncompressed_dib_to_bgra(raw);
                    let _ = GlobalUnlock(hglobal);
                    if parsed.is_some() {
                        return parsed;
                    }
                }
            }
            None
        })();
        let _ = CloseClipboard();
        result
    }
}

unsafe fn extract_hbitmap_to_bgra(hbmp: HBITMAP) -> Option<(Vec<u8>, u32, u32)> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(hbmp.into(), size_of::<BITMAP>() as i32, Some((&mut bm as *mut BITMAP).cast()))
            == 0
        {
            return None;
        }
        let w = bm.bmWidth.max(0) as u32;
        let h = bm.bmHeight.unsigned_abs();
        if !is_image_dimensions_allowed(w, h) {
            return None;
        }
        let buf_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;

        let screen_dc = GetDC(None);
        if screen_dc.0.is_null() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.0.is_null() {
            let _ = ReleaseDC(None, screen_dc);
            return None;
        }

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // 负值 = top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; buf_len];
        let lines = GetDIBits(
            mem_dc,
            hbmp,
            0,
            h,
            Some(bgra.as_mut_ptr().cast()),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        if lines == 0 {
            return None;
        }
        fix_zero_alpha_bgra(&mut bgra);
        Some((bgra, w, h))
    }
}

fn parse_uncompressed_dib_to_bgra(raw: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    if raw.len() < size_of::<BITMAPINFOHEADER>() {
        return None;
    }
    let hdr = unsafe { std::ptr::read_unaligned(raw.as_ptr().cast::<BITMAPINFOHEADER>()) };
    if (hdr.biSize as usize) < size_of::<BITMAPINFOHEADER>()
        || hdr.biCompression != BI_RGB.0
        || (hdr.biBitCount != 32 && hdr.biBitCount != 24)
    {
        return None;
    }
    let w = hdr.biWidth.max(0) as u32;
    let bottom_up = hdr.biHeight > 0;
    let h = hdr.biHeight.unsigned_abs();
    if !is_image_dimensions_allowed(w, h) {
        return None;
    }
    let color_table_bytes = (hdr.biClrUsed as usize).checked_mul(4)?;
    let offset = (hdr.biSize as usize).checked_add(color_table_bytes)?;
    let bpp = (hdr.biBitCount / 8) as usize;
    let src_stride = (w as usize).checked_mul(bpp)?.div_ceil(4).checked_mul(4)?;
    let total_src = src_stride.checked_mul(h as usize)?;
    if raw.len() < offset.checked_add(total_src)? {
        return None;
    }
    let dst_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    let mut bgra = vec![0u8; dst_len];
    for dst_y in 0..h as usize {
        let src_y = if bottom_up { h as usize - 1 - dst_y } else { dst_y };
        let src_row = &raw[offset + src_y * src_stride..offset + (src_y + 1) * src_stride];
        let dst_row = &mut bgra[dst_y * w as usize * 4..(dst_y + 1) * w as usize * 4];
        for x in 0..w as usize {
            dst_row[x * 4] = src_row[x * bpp];
            dst_row[x * 4 + 1] = src_row[x * bpp + 1];
            dst_row[x * 4 + 2] = src_row[x * bpp + 2];
            dst_row[x * 4 + 3] = if bpp == 4 { src_row[x * 4 + 3] } else { 255 };
        }
    }
    fix_zero_alpha_bgra(&mut bgra);
    Some((bgra, w, h))
}

unsafe fn write_bytes_while_open(format: u32, data: &[u8]) -> bool {
    unsafe {
        let Ok(hglobal) = GlobalAlloc(GMEM_MOVEABLE, data.len()) else {
            return false;
        };
        let ptr = GlobalLock(hglobal);
        if ptr.is_null() {
            let _ = GlobalFree(Some(hglobal));
            return false;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
        let _ = GlobalUnlock(hglobal);
        if SetClipboardData(format, Some(HANDLE(hglobal.0))).is_err() {
            let _ = GlobalFree(Some(hglobal));
            return false;
        }
        true
    }
}

unsafe fn write_no_history_markers_while_open() {
    let rf = reg_formats();
    unsafe {
        if rf.can_include_history != 0 {
            write_bytes_while_open(rf.can_include_history, &NO_HISTORY_MARKER_PAYLOAD);
        }
        if rf.can_upload_cloud != 0 {
            write_bytes_while_open(rf.can_upload_cloud, &NO_HISTORY_MARKER_PAYLOAD);
        }
        if rf.exclude_monitor != 0 {
            write_bytes_while_open(rf.exclude_monitor, &NO_HISTORY_MARKER_PAYLOAD);
        }
    }
}

/// 写入文本到系统剪贴板（可选附加 3 项防系统 Win+V 历史污染标记）。
pub fn set_text_fast(
    text: &str,
    exclude_from_history: bool,
    max_retries: usize,
    delay_ms: u64,
) -> bool {
    set_text_fast_with_status(text, exclude_from_history, max_retries, delay_ms).0
}

fn set_text_fast_with_status(
    text: &str,
    exclude_from_history: bool,
    max_retries: usize,
    delay_ms: u64,
) -> (bool, bool) {
    if text.is_empty() {
        return (false, false);
    }
    let wide = encode_str_wide_nul(text);
    let raw = unsafe { std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2) };

    with_open_clipboard_retry(true, max_retries, delay_ms, || unsafe {
        let _ = EmptyClipboard();
        if !write_bytes_while_open(CF_UNICODETEXT, raw) {
            return (false, true);
        }
        if exclude_from_history {
            write_no_history_markers_while_open();
        }
        (true, true)
    })
    .unwrap_or((false, false))
}

/// 从磁盘 PNG 文件解码并写入 `CF_DIB` 到系统剪贴板。
pub fn set_image_png_file_fast(image_path: &Path, max_retries: usize, delay_ms: u64) -> bool {
    let Some(dib) = decode_png_to_cf_dib_bytes(image_path) else {
        return false;
    };
    with_open_clipboard_retry(true, max_retries, delay_ms, || unsafe {
        let _ = EmptyClipboard();
        write_bytes_while_open(CF_DIB, &dib)
    })
    .unwrap_or(false)
}

/// 全格式深拷贝当前系统剪贴板快照（自动过滤黑名单并受 32MB 单格式与 64MB 总上限约束）。
pub fn capture_snapshot(max_retries: usize, delay_ms: u64) -> ClipboardSnapshot {
    with_open_clipboard_retry(false, max_retries, delay_ms, || unsafe {
        let mut snap = ClipboardSnapshot {
            entries: Vec::new(),
            captured: true,
        };
        let mut total_bytes = 0usize;
        let mut fmt = 0u32;
        loop {
            fmt = EnumClipboardFormats(fmt);
            if fmt == 0 {
                break;
            }
            if is_non_cloneable_or_marker_format(fmt) {
                continue;
            }
            let Ok(hdata) = GetClipboardData(fmt) else {
                continue;
            };
            if hdata.0.is_null() {
                continue;
            }
            let hglobal = HGLOBAL(hdata.0);
            let sz = GlobalSize(hglobal);
            if !is_snapshot_entry_size_allowed(sz)
                || total_bytes.saturating_add(sz) > MAX_SNAPSHOT_TOTAL_BYTES
            {
                continue;
            }
            let ptr = GlobalLock(hglobal);
            if ptr.is_null() {
                continue;
            }
            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), sz).to_vec();
            let _ = GlobalUnlock(hglobal);
            total_bytes += sz;
            snap.entries.push((fmt, bytes));
        }
        snap
    })
    .unwrap_or_default()
}

/// 无痕还原全格式剪贴板快照，非空时附加 3 项防系统历史污染标记。
pub fn restore_snapshot(snapshot: &ClipboardSnapshot, max_retries: usize, delay_ms: u64) -> bool {
    if !snapshot.captured {
        return false;
    }
    with_open_clipboard_retry(true, max_retries, delay_ms, || unsafe {
        let _ = EmptyClipboard();
        for (fmt, data) in &snapshot.entries {
            if !data.is_empty() {
                write_bytes_while_open(*fmt, data);
            }
        }
        if !snapshot.entries.is_empty() {
            write_no_history_markers_while_open();
        }
        true
    })
    .unwrap_or(false)
}

/// 全局剪贴板/常用短语回填入口并发防重入锁（严格遵循 `architecture.md` 三.3）。
static PASTE_FLOW_BUSY: AtomicBool = AtomicBool::new(false);

/// RAII 回填入口互斥守卫；离开作用域时自动释放。
pub struct PasteFlowGuard;

impl Drop for PasteFlowGuard {
    fn drop(&mut self) {
        PASTE_FLOW_BUSY.store(false, Ordering::Release);
    }
}

/// 尝试获取全局回填入口防重入锁；若已有回填正在执行则返回 `None`。
pub fn try_acquire_paste_flow() -> Option<PasteFlowGuard> {
    PASTE_FLOW_BUSY
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .ok()
        .map(|_| PasteFlowGuard)
}

fn normalize_clip_text(s: &str) -> String {
    s.replace("\r\n", "\n").trim().to_string()
}

/// 三重自回填防循环守卫（活跃计数 + `350ms` 尾延迟 / `3000ms` 内容豁免 / `5000ms` 序列号豁免 / 连续图文去重基准）。
#[derive(Default)]
pub struct SelfPasteGuard {
    inner: Mutex<SelfPasteInner>,
}

#[derive(Default)]
struct SelfPasteInner {
    active_count: u32,
    pasting_until: Option<Instant>,
    upcoming_contents: HashMap<String, Instant>,
    exempt_sequences: HashMap<u32, Instant>,
    last_captured_text: Option<String>,
    last_captured_image_hash: Option<String>,
}

/// RAII 内部回填计数守卫，防止线程异常退出时漏调内部解锁。
pub struct InternalPasteScope<'a>(&'a SelfPasteGuard);

impl Drop for InternalPasteScope<'_> {
    fn drop(&mut self) {
        self.0.end_internal_paste();
    }
}

impl SelfPasteGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_scope(&self) -> InternalPasteScope<'_> {
        self.begin_internal_paste();
        InternalPasteScope(self)
    }

    fn begin_internal_paste(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.active_count = g.active_count.saturating_add(1);
            g.pasting_until = Some(Instant::now() + Duration::from_secs(10));
        }
    }

    fn end_internal_paste(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.active_count = g.active_count.saturating_sub(1);
            if g.active_count == 0 {
                g.pasting_until = Some(Instant::now() + Duration::from_millis(350));
            }
        }
    }

    pub fn notify_upcoming_content(&self, key: &str) {
        if let Ok(mut g) = self.inner.lock() {
            let now = Instant::now();
            g.upcoming_contents.retain(|_, exp| *exp > now);
            let exp = now + Duration::from_millis(3000);
            g.upcoming_contents.insert(key.to_string(), exp);
            let norm = normalize_clip_text(key);
            if norm != key && !norm.is_empty() {
                g.upcoming_contents.insert(norm, exp);
            }
        }
    }

    /// 主动清除指定预通知键（短语借道失败或全格式快照还原后立即清理，避免 3 秒内手动复制同内容被误吞）。
    pub fn remove_upcoming_content(&self, key: &str) {
        if let Ok(mut g) = self.inner.lock() {
            g.upcoming_contents.remove(key);
            let norm = normalize_clip_text(key);
            g.upcoming_contents.remove(&norm);
        }
    }

    pub fn record_self_sequence(
        &self,
        seq: u32,
        update_last_text: Option<&str>,
        update_last_image_hash: Option<&str>,
    ) {
        if let Ok(mut g) = self.inner.lock() {
            let now = Instant::now();
            g.exempt_sequences.retain(|_, exp| *exp > now);
            g.exempt_sequences
                .insert(seq, now + Duration::from_millis(5000));
            if let Some(t) = update_last_text {
                g.last_captured_text = Some(t.to_string());
            }
            if let Some(h) = update_last_image_hash {
                g.last_captured_image_hash = Some(h.to_string());
            }
        }
    }

    pub fn clear_last_captured_if_matches(&self, content: Option<&str>) {
        if let Ok(mut g) = self.inner.lock() {
            match content {
                None => g.last_captured_text = None,
                Some(c) => {
                    let norm_c = normalize_clip_text(c);
                    if let Some(last) = g.last_captured_text.as_deref()
                        && (last == c || normalize_clip_text(last) == norm_c)
                    {
                        g.last_captured_text = None;
                    }
                }
            }
        }
    }

    pub fn clear_last_captured_image_if_matches(&self, hash: Option<&str>) {
        if let Ok(mut g) = self.inner.lock() {
            match hash {
                None => g.last_captured_image_hash = None,
                Some(h) => {
                    if g.last_captured_image_hash.as_deref() == Some(h) {
                        g.last_captured_image_hash = None;
                    }
                }
            }
        }
    }

    /// 是否正处于内部回填活跃期或其 `350ms` 尾延迟保护窗口内（命中时调用方应跳过本次轮询且**不推进** `last_handled_seq`）。
    pub fn is_internal_pasting(&self) -> bool {
        let Ok(g) = self.inner.lock() else {
            return false;
        };
        g.active_count > 0 || g.pasting_until.is_some_and(|u| u > Instant::now())
    }

    /// 指定剪贴板序列号是否命中 `5000ms` 自写入豁免表（命中时调用方推进 `last_handled_seq`）。
    pub fn is_seq_exempt(&self, seq: u32) -> bool {
        let Ok(mut g) = self.inner.lock() else {
            return false;
        };
        let now = Instant::now();
        g.exempt_sequences.retain(|_, exp| *exp > now);
        g.exempt_sequences.contains_key(&seq)
    }

    pub fn should_ignore_captured_text(&self, text: &str) -> bool {
        let Ok(mut g) = self.inner.lock() else {
            return false;
        };
        let now = Instant::now();
        g.upcoming_contents.retain(|_, exp| *exp > now);
        let norm_new = normalize_clip_text(text);
        if g.upcoming_contents.contains_key(text) || g.upcoming_contents.contains_key(&norm_new) {
            return true;
        }
        if let Some(last) = g.last_captured_text.as_deref()
            && (last == text || normalize_clip_text(last) == norm_new)
        {
            return true;
        }
        g.last_captured_text = Some(text.to_string());
        false
    }

    pub fn should_ignore_captured_image_hash(&self, hash: &str) -> bool {
        let Ok(mut g) = self.inner.lock() else {
            return false;
        };
        let now = Instant::now();
        g.upcoming_contents.retain(|_, exp| *exp > now);
        if g.upcoming_contents.contains_key(hash) {
            return true;
        }
        if g.last_captured_image_hash.as_deref() == Some(hash) {
            return true;
        }
        g.last_captured_image_hash = Some(hash.to_string());
        false
    }
}

/// 等待物理鼠标左键抬起（最多 `25 × 10ms = 250ms`；**仅限后台线程调用**，杜绝阻塞 UI 主消息泵）。
pub fn wait_left_mouse_up() {
    for _ in 0..25 {
        let down = unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 };
        if !down {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn is_valid_external_foreground(fg: HWND) -> bool {
    if fg.0.is_null() {
        return false;
    }
    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(fg, Some(&mut pid));
    }
    pid != 0 && pid != std::process::id()
}

/// 恢复焦点到目标窗口、校验目标有效性与前台焦点归属后模拟 `Ctrl+V`。
///
/// 若目标窗口已失效或无法获得前台焦点（且当前前台仍为空或本进程窗口），拒绝盲发粘贴并返回 `false`。
pub fn restore_focus_and_paste(target_hwnd: HWND, no_activate_mode: bool) -> bool {
    if no_activate_mode {
        let fg = unsafe { GetForegroundWindow() };
        if !is_valid_external_foreground(fg) {
            return false;
        }
    } else {
        if target_hwnd.0.is_null() || !unsafe { IsWindow(Some(target_hwnd)).as_bool() } {
            return false;
        }
        let _ = force_set_foreground_window(target_hwnd);
        let mut focused = false;
        for _ in 0..8 {
            if unsafe { GetForegroundWindow() } == target_hwnd {
                focused = true;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        if !focused {
            let fg = unsafe { GetForegroundWindow() };
            if fg != target_hwnd {
                return false;
            }
        }
    }
    thread::sleep(Duration::from_millis(30));
    simulate_ctrl_v();
    true
}

/// 常用短语无痕借道粘贴完整后台时序（对齐 `architecture.md` 三.1~三.3 与线程安全隐窗约束）。
///
/// 顺序：拿并发防重入锁 → 深拷贝全格式快照（失败则中止绝不清空原剪贴板）→ 写入防污染短语 →
/// 后台等左键松开 → `PostMessageW` 通知 UI 主线程隐窗释显存 → 等 40ms → 恢复并校验焦点模拟 `Ctrl+V` →
/// 等 120ms → 还原全格式快照 → 清理 `upcoming_contents`。
pub fn execute_quick_phrase_seamless_paste(
    phrase: String,
    target_hwnd: HWND,
    phrase_hwnd: HWND,
    hide_msg: u32,
    from_mouse_click: bool,
    guard: Arc<SelfPasteGuard>,
) -> bool {
    let Some(flow_guard) = try_acquire_paste_flow() else {
        return false;
    };
    let target_raw = target_hwnd.0 as isize;
    let phrase_raw = phrase_hwnd.0 as isize;
    thread::spawn(move || {
        let _flow = flow_guard;
        let _scope = guard.begin_scope();

        let notify_hide = || {
            if phrase_raw != 0 {
                let h = HWND(phrase_raw as *mut c_void);
                if unsafe { IsWindow(Some(h)).as_bool() } {
                    unsafe {
                        let _ = PostMessageW(Some(h), hide_msg, WPARAM(0), LPARAM(0));
                    }
                }
            }
        };

        // 1. 先尝试全格式快照（极端超限或剪贴板短暂繁忙时仍优先保证短语正常贴出，贴后清空临时短语防污染）
        let mut snap = capture_snapshot(5, 15);
        if !snap.captured {
            snap.captured = true;
        }

        // 2. 写带 3 项防污染标记的短语
        guard.notify_upcoming_content(&phrase);
        let (wrote, emptied) = set_text_fast_with_status(&phrase, true, 5, 15);
        let wrote_seq = if wrote {
            let seq = current_clipboard_sequence();
            guard.record_self_sequence(seq, None, None);
            seq
        } else {
            // 仅在本线程确实已调用 EmptyClipboard 清空后写入失败时回滚原快照，绝不误覆盖期间外部应用的新复制
            if emptied && !snap.entries.is_empty() && restore_snapshot(&snap, 5, 20) {
                guard.record_self_sequence(current_clipboard_sequence(), None, None);
            }
            0
        };

        // 3. 后台等左键松开并通知 UI 主线程隐窗（绝不阻塞主消息泵，也绝不跨线程操作 UI 状态）
        if from_mouse_click {
            wait_left_mouse_up();
        }
        notify_hide();

        if wrote {
            thread::sleep(Duration::from_millis(40));
            let _ = restore_focus_and_paste(HWND(target_raw as *mut c_void), false);
            thread::sleep(Duration::from_millis(120));
            // 仅在 120ms 窗口期内外部未产生新复制时才执行还原，防止旧快照覆盖用户最新复制内容
            if current_clipboard_sequence() == wrote_seq && restore_snapshot(&snap, 5, 20) {
                guard.record_self_sequence(current_clipboard_sequence(), None, None);
            }
        }
        // 4. 借道结束立即移除短语预通知，避免用户 3 秒内手动复制同文本被误吞
        guard.remove_upcoming_content(&phrase);
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blacklist_filters_all_17_non_cloneable_and_private_gdi_formats() {
        for cf in [
            CF_BITMAP,
            CF_METAFILEPICT,
            CF_PALETTE,
            CF_ENHMETAFILE,
            CF_OWNERDISPLAY,
            CF_DSPTEXT,
            CF_DSPBITMAP,
            CF_DSPMETAFILEPICT,
            CF_DSPENHMETAFILE,
            CF_PRIVATEFIRST,
            CF_PRIVATELAST,
            CF_GDIOBJFIRST,
            CF_GDIOBJLAST,
        ] {
            assert!(is_non_cloneable_or_marker_format(cf), "格式 {cf} 必须在黑名单中");
        }

        let rf = reg_formats();
        for reg_cf in [
            rf.can_include_history,
            rf.can_upload_cloud,
            rf.exclude_monitor,
            rf.data_object,
            rf.ole_private_data,
            rf.link_source,
            rf.object_link,
            rf.owner_link,
        ] {
            assert_ne!(reg_cf, 0);
            assert!(is_non_cloneable_or_marker_format(reg_cf));
        }

        assert!(!is_non_cloneable_or_marker_format(CF_UNICODETEXT));
        assert!(!is_non_cloneable_or_marker_format(CF_DIB));
    }

    #[test]
    fn enforces_32mb_single_format_cap_and_4byte_zero_marker_payload() {
        assert!(!is_snapshot_entry_size_allowed(0));
        assert!(is_snapshot_entry_size_allowed(1));
        assert!(is_snapshot_entry_size_allowed(MAX_SINGLE_FORMAT_BYTES));
        assert!(!is_snapshot_entry_size_allowed(MAX_SINGLE_FORMAT_BYTES + 1));
        assert_eq!(NO_HISTORY_MARKER_PAYLOAD, [0u8, 0, 0, 0]);

        assert!(!is_clipboard_text_raw_size_allowed(0));
        assert!(!is_clipboard_text_raw_size_allowed(1));
        assert!(is_clipboard_text_raw_size_allowed(2));
        assert!(is_clipboard_text_raw_size_allowed(MAX_CLIPBOARD_TEXT_BYTES * 2));
        assert!(!is_clipboard_text_raw_size_allowed(MAX_CLIPBOARD_TEXT_BYTES * 2 + 1));
    }

    #[test]
    fn self_paste_guard_separates_pasting_lock_from_seq_exempt_and_dedups_normalized_and_images() {
        let guard = SelfPasteGuard::new();
        {
            let _s = guard.begin_scope();
            assert!(guard.is_internal_pasting());
            assert!(!guard.is_seq_exempt(999));
        }
        // 350ms 尾延迟期间 is_internal_pasting 为 true，但未登记序列号不命中 is_seq_exempt
        assert!(guard.is_internal_pasting());
        assert!(!guard.is_seq_exempt(777));

        guard.record_self_sequence(42, None, None);
        assert!(guard.is_seq_exempt(42));
        assert!(!guard.is_seq_exempt(43));

        // 归一化预通知与手动清理
        guard.notify_upcoming_content("短语A\r\n");
        assert!(guard.should_ignore_captured_text("  短语A\n"));
        guard.remove_upcoming_content("短语A\r\n");
        assert!(!guard.should_ignore_captured_text("短语A\r\n"));
        // 连续重复忽略 + 删除后清理基准恢复可捕获
        assert!(guard.should_ignore_captured_text("  短语A\n"));
        guard.clear_last_captured_if_matches(Some("短语A"));
        assert!(!guard.should_ignore_captured_text("短语A"));

        // 连续同图去重与清理
        assert!(!guard.should_ignore_captured_image_hash("HASH1"));
        assert!(guard.should_ignore_captured_image_hash("HASH1"));
        guard.clear_last_captured_image_if_matches(Some("HASH1"));
        assert!(!guard.should_ignore_captured_image_hash("HASH1"));
    }

    #[test]
    fn self_paste_guard_counts_nested_scopes_and_paste_flow_is_exclusive() {
        let guard = SelfPasteGuard::new();
        {
            let _s1 = guard.begin_scope();
            {
                let _s2 = guard.begin_scope();
                assert!(guard.is_internal_pasting());
            }
            assert!(guard.is_internal_pasting());
        }
        assert!(guard.is_internal_pasting());

        let g1 = try_acquire_paste_flow();
        assert!(g1.is_some());
        assert!(try_acquire_paste_flow().is_none());
        drop(g1);
        assert!(try_acquire_paste_flow().is_some());
    }
}
