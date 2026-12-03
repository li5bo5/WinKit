#![cfg_attr(not(test), windows_subsystem = "windows")]

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    HINSTANCE, HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    PAGE_READWRITE, UnmapViewOfFile,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId, ReleaseMutex};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VK_BACK, keybd_event,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, TranslateMessage,
    WM_APP, WM_ENDSESSION, WM_LBUTTONDBLCLK, WM_QUERYENDSESSION, WM_RBUTTONUP, WM_SETTINGCHANGE,
    WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use winkit::domain::breadcrumbs::{
    BreadcrumbRing, MAX_CRASH_LOG_BYTES, SESSION_MAP_CAPACITY_BYTES, format_abnormal_exit_report,
    format_panic_report,
};
use winkit::domain::model::{AppSettings, ClipboardItem, RecycleBinItem, TodoItem};
use winkit::platform::clipboard_io::{SelfPasteGuard, set_clipboard_owner_hwnd};
use winkit::platform::hooks::{
    GlobalHooksGuard, WM_APP_GLOBAL_MOUSE_DOWN, WM_APP_HOTKEY_CLIPBOARD, WM_APP_HOTKEY_ESC,
    WM_APP_HOTKEY_TODO, WM_APP_KEY_CAPTURED, WM_APP_NOACTIVATE_LOST, WM_APP_NOACTIVATE_NAV,
    WM_APP_QUICK_PHRASE, update_hook_config,
};
use winkit::platform::theme_sys::{ThemePalette, check_and_sync_auto_start_path};
use winkit::platform::tray::{SystemTray, TIMER_TRAY_RETRY, TrayMenuAction, WM_TRAYICON};
use winkit::platform::win_layer::{encode_wide_nul, register_step_recorder};
use winkit::storage::jsonl::{
    DebouncedJsonLinesStorage, JsonLinesStorage, SettingsStore, append_crash_log_with_rotation,
    recover_and_remove_session_diag,
};
use winkit::storage::paths::AppPaths;
use winkit::ui::gpu::SharedGpu;
use winkit::ui::windows::about::{close_about_window, show_about_window, update_about_theme};
use winkit::ui::windows::already_running::show_already_running_modal;
use winkit::ui::windows::clipboard_main::{
    apply_clipboard_settings, clear_unpinned_clipboard_items, clipboard_window_hwnd,
    flush_clipboard_storage, handle_clipboard_escape, handle_clipboard_global_mouse_down,
    handle_clipboard_no_activate_lost, handle_clipboard_no_activate_nav, hide_clipboard_window,
    init_clipboard_window, toggle_clipboard_window, update_clipboard_theme,
};
use winkit::ui::windows::quick_phrase::{
    handle_quick_phrase_global_mouse_down, hide_quick_phrase_window, init_quick_phrase_window,
    quick_phrase_window_hwnd, show_quick_phrase_near_caret, update_quick_phrase_theme,
};
use winkit::ui::windows::settings::{
    SettingsCallbacks, close_settings_window, handle_settings_hotkey_captured,
    show_settings_window, sync_settings_todo_layer_if_open, update_settings_theme,
};
use winkit::ui::windows::todo_edit::{close_todo_edit_dialog, set_auxiliary_popup_hwnds};
use winkit::ui::windows::todo_history::{close_todo_history_window, refresh_todo_history_if_open};
use winkit::ui::windows::todo_main::{
    TodoHostCallbacks, apply_todo_settings, flush_todo_storage, init_todo_main_window,
    open_todo_history, reset_todo_to_default_bounds, todo_main_hwnd, toggle_todo_visibility,
    update_todo_theme,
};
use winkit::ui::windows::tray_menu::{
    close_tray_menu, handle_tray_menu_global_mouse_down, is_tray_menu_open, show_tray_menu,
    update_tray_menu_theme,
};
use winkit::ui::windows::window_shell::{
    WM_APP_STORAGE_FAULT, notify_storage_fault, register_fault_alert_hwnd, show_native_warning_box,
    take_pending_storage_faults,
};

/// 系统级单实例互斥体名称（与 C# v2.11.4 严格保持一致，防止新旧版本双开）。
const SINGLE_INSTANCE_MUTEX_NAME: PCWSTR = w!("WinKit_SingleInstance_Mutex_li5bo5");
const DISPATCHER_CLASS: PCWSTR = w!("WinKit_AppDispatcher_v3");
const WM_APP_SHOW_QUICK_PHRASE: u32 = WM_APP + 110;
const WM_DWMCOLORIZATIONCOLORCHANGED: u32 = 0x0320;

static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);

/// 全局诊断状态，供运行期轨迹记录、panic hook 与正常退出共享。
static DIAGNOSTICS: OnceLock<Mutex<Option<DiagnosticRuntime>>> = OnceLock::new();

struct AppRuntime {
    dispatcher_hwnd: HWND,
    paths: AppPaths,
    gpu: Rc<SharedGpu>,
    settings_store: Rc<SettingsStore>,
    settings: AppSettings,
    palette: ThemePalette,
    tray: SystemTray,
    alerted_fault_files: HashSet<&'static str>,
    _hooks: GlobalHooksGuard,
}

thread_local! {
    static APP_RUNTIME: RefCell<Option<AppRuntime>> = const { RefCell::new(None) };
}

fn main() -> ExitCode {
    // 1. 启用 Per-Monitor V2 DPI 感知
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // 2. 初始化 STA COM 环境
    let _com_guard = ComApartmentGuard::init_sta();

    // 3. 系统级单实例互斥锁检测
    let _single_instance = match SingleInstanceGuard::acquire() {
        SingleInstanceOutcome::Acquired(guard) => guard,
        SingleInstanceOutcome::AlreadyRunning => {
            show_already_running_notice();
            return ExitCode::SUCCESS;
        }
        SingleInstanceOutcome::Failed => {
            show_native_warning_box(
                "WinKit 启动失败",
                "无法创建系统单实例互斥锁，请检查当前系统账户权限或资源状态。",
            );
            return ExitCode::FAILURE;
        }
    };

    // 4. 初始化便携目录、异常恢复、16KB .session.diag 与全局 panic hook
    let paths = AppPaths::from_current_exe().unwrap_or_else(|_| AppPaths::from_base_dir("."));
    let data_dir_err = init_diagnostics(paths.clone());
    register_step_recorder(record_step);
    install_panic_hook();
    check_and_sync_auto_start_path();
    if let Err(err) = data_dir_err {
        show_native_warning_box(
            "WinKit 目录权限提醒",
            &format!(
                "无法在程序同级目录创建或写入 Data 数据文件夹（{err}）。\n当前会话中的设置、待办与剪贴板记录将无法保存，请将整个 WinKit 文件夹移至有写入权限的位置运行。"
            ),
        );
    }

    // 5. 加载配置与主题色板
    let settings_store = Rc::new(SettingsStore::new(
        paths.settings(),
        paths.legacy_settings_json(),
    ));
    let (settings, _) = settings_store.load();
    let palette = ThemePalette::resolve(&settings.theme_mode, settings.window_opacity);

    // 6. 创建全进程共享 GPU 引擎与隐形主消息调度窗口
    let Ok(gpu) = SharedGpu::new().map(Rc::new) else {
        shutdown_diagnostics("GpuInitFailed");
        show_native_warning_box(
            "WinKit 启动失败",
            "图形渲染组件初始化失败（Direct3D 11 / DirectComposition 及软件回退均不可用），程序即将退出。",
        );
        return ExitCode::FAILURE;
    };
    gpu.set_content_font_size(settings.content_font_size);
    let taskbar_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    TASKBAR_CREATED_MSG.store(taskbar_msg, Ordering::Relaxed);
    let dispatcher_hwnd = create_dispatcher_window();
    set_clipboard_owner_hwnd(dispatcher_hwnd);
    register_fault_alert_hwnd(dispatcher_hwnd);

    // 7. 初始化数据持久化与剪贴板自回填守卫
    let todo_store = Rc::new(DebouncedJsonLinesStorage::<TodoItem>::new(
        paths.todos(),
        true,
    ));
    let recycle_store = Rc::new(JsonLinesStorage::<RecycleBinItem>::new(
        paths.recycle_bin(),
        true,
    ));
    let clip_store = Arc::new(DebouncedJsonLinesStorage::<ClipboardItem>::new(
        paths.clipboard(),
        true,
    ));
    let paste_guard = Arc::new(SelfPasteGuard::new());

    // 8. 实例化 3 大核心常驻/按需窗口
    let todo_callbacks = TodoHostCallbacks {
        on_save_settings_silent: Rc::new(|new_s| {
            save_settings_silent(new_s);
        }),
        on_taskbar_recreated: Rc::new(|| {
            APP_RUNTIME.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(rt) = guard.as_mut()
                {
                    rt.tray.ensure_visible();
                }
            });
        }),
    };
    let _todo_hwnd = init_todo_main_window(
        Rc::clone(&gpu),
        settings.clone(),
        palette,
        Rc::clone(&todo_store),
        Rc::clone(&recycle_store),
        todo_callbacks,
    );
    let clip_hwnd = init_clipboard_window(
        Rc::clone(&gpu),
        settings.clone(),
        palette,
        paths.clone(),
        Arc::clone(&clip_store),
        Arc::clone(&paste_guard),
    );
    let phrase_hwnd = init_quick_phrase_window(
        Rc::clone(&gpu),
        palette,
        paths.clone(),
        paste_guard,
    );
    set_auxiliary_popup_hwnds(clip_hwnd, phrase_hwnd);

    // 9. 系统托盘（含主窗定时器 4×1200ms 重试）与全局低级键盘/鼠标钩子
    let mut tray = SystemTray::new(dispatcher_hwnd);
    tray.start_startup_retries();

    // 读熔断可见提示（异步投递至消息泵，确保零借用弹原生警告框 + 托盘气泡）
    if settings_store.has_read_fault() {
        notify_storage_fault("settings.jsonl");
    }
    if todo_store.has_read_fault() {
        notify_storage_fault("todos.jsonl");
    }
    if recycle_store.has_read_fault() {
        notify_storage_fault("recycle_bin.jsonl");
    }
    if clip_store.has_read_fault() {
        notify_storage_fault("clipboard.jsonl");
    }

    update_hook_config(
        &settings.hotkey_todo_top_toggle,
        &settings.hotkey_clipboard_toggle,
        settings.paste_enable_monitoring,
        settings.quick_phrase_enabled,
        &settings.quick_phrase_trigger_key,
    );
    let hooks = GlobalHooksGuard::install(dispatcher_hwnd);
    let (kb_ok, mouse_ok) = hooks.install_status();
    record_step("Hooks", &format!("钩子安装状态 kb={kb_ok}, mouse={mouse_ok}"));
    if !kb_ok || !mouse_ok {
        tray.show_warning_balloon(
            "WinKit 热键/钩子提醒",
            "全局钩子安装未完全成功（可能被安全软件拦截），全局快捷键或点击外部自动收起功能将受限。",
        );
    }

    APP_RUNTIME.with(|cell| {
        *cell.borrow_mut() = Some(AppRuntime {
            dispatcher_hwnd,
            paths,
            gpu,
            settings_store,
            settings,
            palette,
            tray,
            alerted_fault_files: HashSet::new(),
            _hooks: hooks,
        });
    });

    record_step(
        "App",
        concat!(
            "WinKit v",
            env!("CARGO_PKG_VERSION"),
            " 全模块初始化完成，进入主消息循环"
        ),
    );

    // 10. 主消息循环（静止态完全阻塞等待事件，0% CPU；严格判定 > 0 防 -1 异常死循环）
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // 11. 优雅退出清理（Flush 全部防抖队列、卸载钩子与托盘、删除 .session.diag）
    graceful_cleanup("NormalExit");
    ExitCode::SUCCESS
}

fn graceful_cleanup(reason: &str) {
    static CLEANED_UP: AtomicBool = AtomicBool::new(false);
    if CLEANED_UP.swap(true, Ordering::AcqRel) {
        return;
    }
    close_tray_menu();
    close_todo_edit_dialog();
    close_todo_history_window();
    close_settings_window();
    close_about_window();
    hide_clipboard_window();
    hide_quick_phrase_window(false);
    flush_todo_storage();
    flush_clipboard_storage();

    let hwnds_to_destroy = [
        todo_main_hwnd(),
        clipboard_window_hwnd(),
        quick_phrase_window_hwnd(),
    ];
    for h in hwnds_to_destroy {
        if !h.0.is_null() {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
    }

    // 先移出所有权并释放 RefCell 借用，再销毁调度窗与托盘，彻底杜绝 DestroyWindow 同步重入借用冲突
    let runtime = APP_RUNTIME.with(|cell| cell.try_borrow_mut().ok().and_then(|mut g| g.take()));
    if let Some(mut rt) = runtime {
        rt.tray.remove();
        if !rt.dispatcher_hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(rt.dispatcher_hwnd);
            }
        }
    }

    shutdown_diagnostics(reason);
}

fn save_settings_silent(new_s: AppSettings) {
    let layer_pair = (new_s.todo_is_pinned, new_s.todo_is_pass_through);
    let layer_changed = APP_RUNTIME.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(rt) = guard.as_mut()
        {
            let changed = (rt.settings.todo_is_pinned, rt.settings.todo_is_pass_through) != layer_pair;
            rt.settings = rt.settings.merge_todo_window_state(&new_s);
            let _ = rt.settings_store.save(&rt.settings);
            return changed;
        }
        false
    });
    if layer_changed {
        sync_settings_todo_layer_if_open(layer_pair.0, layer_pair.1);
    }
}

/// 仅刷新全部窗口主题色板、窗口材质与全局内容字号（绝不触发后台图片清理或重置剪贴板轮询周期）。
fn broadcast_theme_only(theme_mode: &str, opacity: i32, content_font_size: i32) {
    let palette = ThemePalette::resolve(theme_mode, opacity);
    APP_RUNTIME.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(rt) = guard.as_mut()
        {
            rt.palette = palette;
            rt.gpu.set_content_font_size(content_font_size);
        }
    });
    update_todo_theme(palette);
    update_clipboard_theme(palette);
    update_quick_phrase_theme(palette);
    update_about_theme(palette);
    update_settings_theme(palette);
    update_tray_menu_theme(palette);
    refresh_todo_history_if_open(Some(palette));
}

fn apply_and_save_full_settings(new_s: AppSettings) {
    let palette = ThemePalette::resolve(&new_s.theme_mode, new_s.window_opacity);
    let merged = APP_RUNTIME.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(rt) = guard.as_mut()
        {
            // 合并偏好配置时保留实时权威待办几何，杜绝保存覆盖刚刚执行的“重置布局”或拖拽
            let merged = rt.settings.merge_preferences_from(&new_s);
            rt.settings = merged.clone();
            rt.palette = palette;
            rt.gpu.set_content_font_size(merged.content_font_size);
            let _ = rt.settings_store.save(&rt.settings);
            return Some(merged);
        }
        None
    });
    let effective = merged.unwrap_or(new_s);

    update_hook_config(
        &effective.hotkey_todo_top_toggle,
        &effective.hotkey_clipboard_toggle,
        effective.paste_enable_monitoring,
        effective.quick_phrase_enabled,
        &effective.quick_phrase_trigger_key,
    );
    apply_todo_settings(effective.clone(), palette);
    apply_clipboard_settings(effective, palette);
    update_quick_phrase_theme(palette);
    update_about_theme(palette);
    update_tray_menu_theme(palette);
    record_step("Settings", "用户已保存并热重载偏好设置");
}

fn open_preferences_window() {
    let init = APP_RUNTIME.with(|cell| {
        cell.try_borrow().ok().and_then(|g| {
            let rt = g.as_ref()?;
            Some((
                Rc::clone(&rt.gpu),
                rt.settings.clone(),
                rt.palette,
                rt.paths.clone(),
            ))
        })
    });
    let Some((gpu, cur_settings, palette, paths)) = init else {
        return;
    };
    show_settings_window(
        gpu,
        cur_settings,
        palette,
        paths,
        SettingsCallbacks {
            on_preview_theme: Rc::new(broadcast_theme_only),
            on_save_settings: Rc::new(apply_and_save_full_settings),
            on_reset_todo_bounds: Rc::new(reset_todo_to_default_bounds),
            on_clear_clipboard_unpinned: Rc::new(clear_unpinned_clipboard_items),
        },
    );
}

fn open_about_dialog() {
    let init = APP_RUNTIME.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|rt| (Rc::clone(&rt.gpu), rt.palette)))
    });
    if let Some((gpu, palette)) = init {
        show_about_window(gpu, palette);
    }
}

fn create_dispatcher_window() -> HWND {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(dispatcher_wnd_proc),
            hInstance: hinst,
            lpszClassName: DISPATCHER_CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc);
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            DISPATCHER_CLASS,
            w!("WinKit Dispatcher"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("创建主调度窗口失败")
    }
}

fn is_theme_setting_change(lparam: LPARAM) -> bool {
    if lparam.0 == 0 {
        return true;
    }
    let ptr = lparam.0 as *const u16;
    let mut ascii_buf = [0u8; 32];
    let mut len = 0usize;
    unsafe {
        while len < ascii_buf.len() {
            let ch = ptr.add(len).read_unaligned();
            if ch == 0 {
                break;
            }
            if ch > 0x7F {
                return false;
            }
            ascii_buf[len] = ch as u8;
            len += 1;
        }
        // 若超过 32 个字符仍未遇到终止符，必不属于目标短键名
        if len == ascii_buf.len() && ptr.add(len).read_unaligned() != 0 {
            return false;
        }
    }
    let name = &ascii_buf[..len];
    name.eq_ignore_ascii_case(b"ImmersiveColorSet")
        || name.eq_ignore_ascii_case(b"WindowsThemeElement")
}

fn refresh_system_theme_if_auto() {
    let sys_theme = APP_RUNTIME.with(|cell| {
        cell.try_borrow().ok().and_then(|g| {
            let rt = g.as_ref()?;
            (rt.settings.theme_mode == "System").then(|| {
                (
                    rt.settings.theme_mode.clone(),
                    rt.settings.window_opacity,
                    rt.settings.content_font_size,
                )
            })
        })
    });
    if let Some((mode, op, font_sz)) = sys_theme {
        broadcast_theme_only(&mode, op, font_sz);
    }
}

unsafe extern "system" fn dispatcher_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar_msg = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
    if taskbar_msg != 0 && msg == taskbar_msg {
        APP_RUNTIME.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && let Some(rt) = guard.as_mut()
            {
                rt.tray.ensure_visible();
            }
        });
        return LRESULT(0);
    }

    match msg {
        WM_APP_HOTKEY_TODO => {
            toggle_todo_visibility();
            LRESULT(0)
        }
        WM_APP_HOTKEY_CLIPBOARD => {
            toggle_clipboard_window();
            LRESULT(0)
        }
        WM_APP_HOTKEY_ESC => {
            // 优先收起托盘菜单，其次短语窗，最后双段响应剪贴板
            if is_tray_menu_open() {
                close_tray_menu();
                return LRESULT(0);
            }
            let phrase_vis = unsafe {
                let h = quick_phrase_window_hwnd();
                !h.0.is_null()
                    && windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(h).as_bool()
            };
            if phrase_vis {
                hide_quick_phrase_window(true);
            } else {
                handle_clipboard_escape();
            }
            LRESULT(0)
        }
        WM_APP_QUICK_PHRASE => {
            // 在主消息循环外置派生退格线程，避免在 WH_KEYBOARD_LL 回调中创建线程导致低级钩子超时摘除
            let dispatch_raw = hwnd.0 as isize;
            let target_wparam = wparam.0;
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(15));
                unsafe {
                    keybd_event(VK_BACK.0 as u8, 0, KEYBD_EVENT_FLAGS(0), 0);
                    keybd_event(VK_BACK.0 as u8, 0, KEYEVENTF_KEYUP, 0);
                }
                thread::sleep(Duration::from_millis(35));
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(dispatch_raw as *mut c_void)),
                        WM_APP_SHOW_QUICK_PHRASE,
                        WPARAM(target_wparam),
                        LPARAM(0),
                    );
                }
            });
            LRESULT(0)
        }
        WM_APP_SHOW_QUICK_PHRASE => {
            let target = HWND(wparam.0 as *mut c_void);
            show_quick_phrase_near_caret(target);
            LRESULT(0)
        }
        WM_APP_KEY_CAPTURED => {
            handle_settings_hotkey_captured(wparam.0 as u32, lparam.0);
            LRESULT(0)
        }
        WM_APP_NOACTIVATE_NAV => {
            handle_clipboard_no_activate_nav(wparam.0 as u32);
            LRESULT(0)
        }
        WM_APP_NOACTIVATE_LOST => {
            handle_clipboard_no_activate_lost();
            LRESULT(0)
        }
        WM_APP_GLOBAL_MOUSE_DOWN => {
            let x = wparam.0 as isize as i32;
            let y = lparam.0 as i32;
            handle_tray_menu_global_mouse_down(x, y);
            handle_clipboard_global_mouse_down(x, y);
            handle_quick_phrase_global_mouse_down(x, y);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_TRAY_RETRY {
                APP_RUNTIME.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(rt) = guard.as_mut()
                    {
                        rt.tray.handle_retry_timer();
                    }
                });
            }
            LRESULT(0)
        }
        WM_APP_STORAGE_FAULT => {
            let pending = take_pending_storage_faults();
            let new_faults: Vec<&'static str> = APP_RUNTIME.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return Vec::new();
                };
                let Some(rt) = guard.as_mut() else {
                    return Vec::new();
                };
                pending
                    .into_iter()
                    .filter(|f| rt.alerted_fault_files.insert(*f))
                    .collect()
            });
            if !new_faults.is_empty() {
                let detail = format!(
                    "检测到数据文件读取异常（{}），已自动进入只读保护模式以防覆盖原数据，请检查 Data 目录及 .bak 备份。",
                    new_faults.join("、")
                );
                record_step("StorageFault", &detail);
                APP_RUNTIME.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(rt) = guard.as_mut()
                    {
                        rt.tray.show_warning_balloon("WinKit 数据保护提醒", &detail);
                    }
                });
                // 严禁持有任何 RefCell 借用时弹窗，保证零重入
                show_native_warning_box("WinKit 数据保护提醒", &detail);
            }
            LRESULT(0)
        }
        WM_TRAYICON => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONDBLCLK {
                let enabled = APP_RUNTIME.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|g| g.as_ref().map(|rt| rt.settings.tray_double_click_todo_enabled))
                        .unwrap_or(true)
                });
                if enabled {
                    toggle_todo_visibility();
                }
            } else if ev == WM_RBUTTONUP {
                let init = APP_RUNTIME.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|g| g.as_ref().map(|rt| (Rc::clone(&rt.gpu), rt.palette)))
                });
                if let Some((gpu, palette)) = init {
                    show_tray_menu(gpu, palette, |act| match act {
                        TrayMenuAction::History => open_todo_history(),
                        TrayMenuAction::Settings => open_preferences_window(),
                        TrayMenuAction::About => open_about_dialog(),
                        TrayMenuAction::Exit => unsafe {
                            PostQuitMessage(0);
                        },
                    });
                }
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if is_theme_setting_change(lparam) {
                refresh_system_theme_if_auto();
            }
            LRESULT(0)
        }
        WM_DWMCOLORIZATIONCOLORCHANGED => {
            refresh_system_theme_if_auto();
            LRESULT(0)
        }
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                graceful_cleanup("SessionEnding");
                unsafe {
                    PostQuitMessage(0);
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

struct ComApartmentGuard {
    initialized: bool,
}

impl ComApartmentGuard {
    fn init_sta() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Self {
            initialized: hr.is_ok(),
        }
    }
}

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

struct SingleInstanceGuard {
    handle: HANDLE,
}

enum SingleInstanceOutcome {
    Acquired(SingleInstanceGuard),
    AlreadyRunning,
    Failed,
}

impl SingleInstanceGuard {
    fn acquire() -> SingleInstanceOutcome {
        unsafe {
            let Ok(handle) = CreateMutexW(None, true, SINGLE_INSTANCE_MUTEX_NAME) else {
                return SingleInstanceOutcome::Failed;
            };
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return SingleInstanceOutcome::AlreadyRunning;
            }
            SingleInstanceOutcome::Acquired(Self { handle })
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.handle);
            let _ = CloseHandle(self.handle);
        }
    }
}

fn show_already_running_notice() {
    let paths = AppPaths::from_current_exe().unwrap_or_else(|_| AppPaths::from_base_dir("."));
    let store = SettingsStore::new(paths.settings(), paths.legacy_settings_json());
    let settings = store.load_readonly();
    let palette = ThemePalette::resolve(&settings.theme_mode, settings.window_opacity);
    show_already_running_modal(palette, settings.content_font_size);
}

struct MappedSessionView {
    file: HANDLE,
    mapping: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

unsafe impl Send for MappedSessionView {}

impl MappedSessionView {
    fn create(path: &Path) -> Option<Self> {
        let wide = encode_wide_nul(path.as_os_str());
        unsafe {
            let file = CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .ok()?;
            if file == INVALID_HANDLE_VALUE {
                return None;
            }
            let mapping = match CreateFileMappingW(
                file,
                None,
                PAGE_READWRITE,
                0,
                SESSION_MAP_CAPACITY_BYTES as u32,
                PCWSTR::null(),
            ) {
                Ok(h) if !h.is_invalid() => h,
                _ => {
                    let _ = CloseHandle(file);
                    return None;
                }
            };
            let view = MapViewOfFile(
                mapping,
                FILE_MAP_ALL_ACCESS,
                0,
                0,
                SESSION_MAP_CAPACITY_BYTES,
            );
            if view.Value.is_null() {
                let _ = CloseHandle(mapping);
                let _ = CloseHandle(file);
                return None;
            }
            Some(Self {
                file,
                mapping,
                view,
            })
        }
    }

    fn write_buffer(&mut self, buf: &[u8; SESSION_MAP_CAPACITY_BYTES]) {
        unsafe {
            std::ptr::copy_nonoverlapping(
                buf.as_ptr(),
                self.view.Value.cast::<u8>(),
                SESSION_MAP_CAPACITY_BYTES,
            );
        }
    }
}

impl Drop for MappedSessionView {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.mapping);
            let _ = CloseHandle(self.file);
        }
    }
}

struct DiagnosticRuntime {
    paths: AppPaths,
    ring: BreadcrumbRing,
    mapped: Option<MappedSessionView>,
    session_diag_path: PathBuf,
}

impl DiagnosticRuntime {
    fn flush_to_map(&mut self) {
        if let Some(mapped) = self.mapped.as_mut() {
            let now = format_local_datetime();
            let buf = self.ring.serialize_session_buffer(&now);
            mapped.write_buffer(&buf);
        }
    }
}

fn init_diagnostics(paths: AppPaths) -> std::io::Result<()> {
    let dir_res = paths.ensure_directories();

    let session_diag_path = paths.session_diag();
    if let Some(previous) = recover_and_remove_session_diag(&session_diag_path) {
        let report = format_abnormal_exit_report(&format_local_datetime(), &previous);
        let _ = append_crash_log_with_rotation(
            &paths.crash_log(),
            &paths.old_crash_log(),
            &report,
            MAX_CRASH_LOG_BYTES,
        );
    }

    let mut ring = BreadcrumbRing::new(
        &format_local_datetime(),
        std::process::id(),
        env!("CARGO_PKG_VERSION"),
    );
    ring.push(
        &format_local_time(),
        current_tid(),
        "App",
        "DiagnosticLogger 已初始化",
    );

    let mapped = MappedSessionView::create(&session_diag_path);
    let mut runtime = DiagnosticRuntime {
        paths,
        ring,
        mapped,
        session_diag_path,
    };
    runtime.flush_to_map();

    let cell = DIAGNOSTICS.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = cell.lock() {
        *guard = Some(runtime);
    }
    dir_res
}

fn record_step(module: &str, action: &str) {
    let Some(cell) = DIAGNOSTICS.get() else {
        return;
    };
    if let Ok(mut guard) = cell.lock()
        && let Some(rt) = guard.as_mut()
    {
        rt.ring
            .push(&format_local_time(), current_tid(), module, action);
        rt.flush_to_map();
    }
}

fn shutdown_diagnostics(reason: &str) {
    let Some(cell) = DIAGNOSTICS.get() else {
        return;
    };
    if let Ok(mut guard) = cell.lock()
        && let Some(mut rt) = guard.take()
    {
        rt.ring
            .push(&format_local_time(), current_tid(), "App", reason);
        rt.flush_to_map();
        drop(rt.mapped.take());
        let _ = fs::remove_file(&rt.session_diag_path);
    }
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "unknown panic payload".to_string()
        };

        let Some(cell) = DIAGNOSTICS.get() else {
            return;
        };
        // 使用 try_lock 避免同线程持锁期间发生 panic 导致递归自死锁
        if let Ok(guard) = cell.try_lock()
            && let Some(rt) = guard.as_ref()
        {
            let report = format_panic_report(
                &format_local_datetime(),
                current_tid(),
                &location,
                &message,
                &rt.ring.snapshot(),
            );
            let _ = append_crash_log_with_rotation(
                &rt.paths.crash_log(),
                &rt.paths.old_crash_log(),
                &report,
                MAX_CRASH_LOG_BYTES,
            );
        }
    }));
}

fn current_tid() -> u32 {
    unsafe { GetCurrentThreadId() }
}

fn format_local_datetime() -> String {
    let st = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}

fn format_local_time() -> String {
    let st = unsafe { GetLocalTime() };
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_todo_window_state_and_preferences_never_clobber_each_other() {
        let current = AppSettings {
            hotkey_todo_top_toggle: "Ctrl+Alt+T".to_string(),
            hotkey_clipboard_toggle: "Ctrl+Alt+C".to_string(),
            quick_phrase_trigger_key: "Q".to_string(),
            paste_max_items: 500,
            theme_mode: "Dark".to_string(),
            window_opacity: 70,
            ..Default::default()
        };

        // 模拟待办窗静音写回几何与置顶/穿透状态
        let stale_incoming = AppSettings {
            todo_window_left: Some(120.0),
            todo_window_top: Some(80.0),
            todo_window_width: Some(320.0),
            todo_window_height: Some(420.0),
            todo_is_pinned: true,
            todo_is_pass_through: true,
            ..Default::default()
        };

        let merged = current.merge_todo_window_state(&stale_incoming);
        assert_eq!(merged.todo_window_left, Some(120.0));
        assert_eq!(merged.todo_window_top, Some(80.0));
        assert_eq!(merged.todo_window_width, Some(320.0));
        assert_eq!(merged.todo_window_height, Some(420.0));
        assert!(merged.todo_is_pinned);
        assert!(merged.todo_is_pass_through);
        assert_eq!(merged.hotkey_todo_top_toggle, "Ctrl+Alt+T");
        assert_eq!(merged.hotkey_clipboard_toggle, "Ctrl+Alt+C");
        assert_eq!(merged.quick_phrase_trigger_key, "Q");
        assert_eq!(merged.paste_max_items, 500);
        assert_eq!(merged.theme_mode, "Dark");
        assert_eq!(merged.window_opacity, 70);

        // 模拟用户先点击“重置布局”（实时几何变为默认 None）再点击偏好设置“保存”（旧草稿仍携旧坐标）
        let mut live_after_reset = merged.clone();
        live_after_reset.todo_window_left = None;
        live_after_reset.todo_window_top = None;
        live_after_reset.todo_window_width = None;
        live_after_reset.todo_window_height = None;

        let mut prefs_draft = merged;
        prefs_draft.theme_mode = "Light".to_string();
        let saved = live_after_reset.merge_preferences_from(&prefs_draft);
        assert_eq!(saved.theme_mode, "Light");
        assert_eq!(saved.todo_window_left, None);
        assert_eq!(saved.todo_window_top, None);
        assert_eq!(saved.todo_window_width, None);
        assert_eq!(saved.todo_window_height, None);
    }
}
