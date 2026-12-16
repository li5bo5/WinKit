use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetSystemMetrics, HICON, IDI_APPLICATION, IMAGE_ICON, KillTimer, LR_DEFAULTCOLOR,
    LoadIconW, LoadImageW, SM_CXSMICON, SM_CYSMICON, SetTimer, WM_APP,
};
use windows::core::PCWSTR;

pub const WM_TRAYICON: u32 = WM_APP + 201;
pub const TIMER_TRAY_RETRY: usize = 9101;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMenuAction {
    History,
    Settings,
    About,
    Exit,
}

pub struct SystemTray {
    hwnd: HWND,
    hicon: HICON,
    added: bool,
    retry_remaining: u8,
    pending_balloons: Vec<(String, String)>,
}

impl SystemTray {
    pub fn new(hwnd: HWND) -> Self {
        let hicon = load_embedded_tray_icon();
        let mut tray = Self {
            hwnd,
            hicon,
            added: false,
            retry_remaining: 0,
            pending_balloons: Vec::new(),
        };
        tray.ensure_visible();
        tray
    }

    fn build_nid(&self) -> NOTIFYICONDATAW {
        let mut tip = [0u16; 128];
        let ver = crate::domain::model::format_display_version(env!("CARGO_PKG_VERSION"));
        let label = format!("WinKit v{ver}");
        for (dst, src) in tip.iter_mut().zip(label.encode_utf16()) {
            *dst = src;
        }
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAYICON,
            hIcon: self.hicon,
            szTip: tip,
            ..Default::default()
        }
    }

    pub fn ensure_visible(&mut self) -> bool {
        let nid = self.build_nid();
        unsafe {
            if self.added && Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() {
                self.flush_pending_balloons();
                return true;
            }
            if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                self.added = true;
                self.flush_pending_balloons();
                return true;
            }
            self.added = false;
            false
        }
    }

    pub fn start_startup_retries(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        self.retry_remaining = 3;
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_TRAY_RETRY, 1200, None);
        }
    }

    pub fn handle_retry_timer(&mut self) {
        self.ensure_visible();
        self.retry_remaining = self.retry_remaining.saturating_sub(1);
        if self.retry_remaining == 0 && !self.hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_TRAY_RETRY);
            }
        }
    }

    pub fn show_warning_balloon(&mut self, title: &str, msg: &str) {
        if !self.added {
            self.pending_balloons
                .push((title.to_string(), msg.to_string()));
            return;
        }
        self.send_balloon_now(title, msg);
    }

    fn flush_pending_balloons(&mut self) {
        if !self.added || self.pending_balloons.is_empty() {
            return;
        }
        let queued = std::mem::take(&mut self.pending_balloons);
        for (title, msg) in queued {
            self.send_balloon_now(&title, &msg);
        }
    }

    fn send_balloon_now(&self, title: &str, msg: &str) {
        let mut nid = self.build_nid();
        nid.uFlags |= NIF_INFO;
        nid.dwInfoFlags = NIIF_WARNING;
        for (dst, src) in nid.szInfoTitle.iter_mut().take(63).zip(title.encode_utf16()) {
            *dst = src;
        }
        for (dst, src) in nid.szInfo.iter_mut().take(255).zip(msg.encode_utf16()) {
            *dst = src;
        }
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn remove(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_TRAY_RETRY);
            }
        }
        self.retry_remaining = 0;
        if self.added {
            let nid = self.build_nid();
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.added = false;
        }
    }
}

impl Drop for SystemTray {
    fn drop(&mut self) {
        self.remove();
        if !self.hicon.0.is_null() {
            unsafe {
                let _ = DestroyIcon(self.hicon);
            }
        }
    }
}

fn load_embedded_tray_icon() -> HICON {
    unsafe {
        let hinst = GetModuleHandleW(None).ok().map(Into::into);
        let cx = GetSystemMetrics(SM_CXSMICON).max(16);
        let cy = GetSystemMetrics(SM_CYSMICON).max(16);
        // 资源 ID = 1，与 build.rs 嵌入的主图标保持一致
        let res_id = PCWSTR(std::ptr::without_provenance::<u16>(1));
        if let Ok(h) = LoadImageW(hinst, res_id, IMAGE_ICON, cx, cy, LR_DEFAULTCOLOR) {
            return HICON(h.0);
        }
        LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
    }
}
