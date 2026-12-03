use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::domain::breadcrumbs::parse_session_diag_bytes;
use crate::domain::model::AppSettings;

/// 读熔断原因分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFaultKind {
    /// 文件包含非空行但全部 JSON 解析失败。
    AllLinesCorrupted,
    /// 文件读取发生 IO 或占用异常。
    IoError,
}

/// JSONL 加载结果报告。
#[derive(Debug)]
pub struct LoadReport<T> {
    pub items: Vec<T>,
    pub corrupted_count: usize,
    pub recovered_with_backup: bool,
    pub fault: Option<ReadFaultKind>,
}

/// 剥离首行可选 UTF-8 BOM 并逐行反序列化 JSONL 内容，返回 `(有效项, 损坏行数)`。
fn parse_jsonl_lines<T: DeserializeOwned>(raw_text: &str) -> (Vec<T>, usize) {
    let mut items = Vec::new();
    let mut corrupted_count = 0usize;

    for (idx, line) in raw_text.lines().enumerate() {
        let clean = if idx == 0 {
            line.trim_start_matches('\u{feff}').trim()
        } else {
            line.trim()
        };
        if clean.is_empty() {
            continue;
        }
        match serde_json::from_str::<T>(clean) {
            Ok(val) => items.push(val),
            Err(_) => corrupted_count += 1,
        }
    }
    (items, corrupted_count)
}

/// 原子写盘 + 逐行容错 + `.corrupt.bak` 自愈 + 熔断保护的 JSONL 存储引擎。
///
/// 严格对齐 C# `Common/JsonLinesStorage.cs`。
#[derive(Debug)]
pub struct JsonLinesStorage<T> {
    file_path: PathBuf,
    tmp_file_path: PathBuf,
    enable_fault_protection: bool,
    has_read_fault: AtomicBool,
    io_lock: Mutex<()>,
    _marker: std::marker::PhantomData<T>,
}

impl<T> JsonLinesStorage<T>
where
    T: Serialize + DeserializeOwned,
{
    pub fn new(file_path: impl Into<PathBuf>, enable_fault_protection: bool) -> Self {
        let file_path = file_path.into();
        let mut tmp_os = file_path.as_os_str().to_os_string();
        tmp_os.push(".tmp");
        let tmp_file_path = PathBuf::from(tmp_os);
        Self {
            file_path,
            tmp_file_path,
            enable_fault_protection,
            has_read_fault: AtomicBool::new(false),
            io_lock: Mutex::new(()),
            _marker: std::marker::PhantomData,
        }
    }

    pub fn has_read_fault(&self) -> bool {
        self.has_read_fault.load(Ordering::Acquire)
    }

    fn mark_read_fault(&self) {
        self.has_read_fault.store(true, Ordering::Release);
    }

    /// 逐行容错加载；仅当明确返回 `ErrorKind::NotFound` 时创建空文件，权限/占用等 IO 错误一律进入熔断。
    pub fn load(&self) -> LoadReport<T> {
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());

        let raw_text = match fs::read_to_string(&self.file_path) {
            Ok(s) => s,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if let Some(parent) = self.file_path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = fs::write(&self.file_path, b"");
                return LoadReport {
                    items: Vec::new(),
                    corrupted_count: 0,
                    recovered_with_backup: false,
                    fault: None,
                };
            }
            Err(_) => {
                if self.enable_fault_protection {
                    self.mark_read_fault();
                    return LoadReport {
                        items: Vec::new(),
                        corrupted_count: 0,
                        recovered_with_backup: false,
                        fault: Some(ReadFaultKind::IoError),
                    };
                }
                return LoadReport {
                    items: Vec::new(),
                    corrupted_count: 0,
                    recovered_with_backup: false,
                    fault: None,
                };
            }
        };

        let (items, corrupted_count) = parse_jsonl_lines::<T>(&raw_text);

        let mut recovered_with_backup = false;
        let mut fault = None;

        if self.enable_fault_protection && corrupted_count > 0 {
            if items.is_empty() {
                // 条件 B：全行损坏触发读熔断，禁止后续保存覆写原文件
                self.mark_read_fault();
                fault = Some(ReadFaultKind::AllLinesCorrupted);
            } else {
                // 条件 A：部分行损坏，保留 .corrupt.bak 备份并自愈返回有效条目
                let mut bak_os = self.file_path.as_os_str().to_os_string();
                bak_os.push(".corrupt.bak");
                let bak_path = PathBuf::from(bak_os);
                if fs::copy(&self.file_path, &bak_path).is_ok() {
                    recovered_with_backup = true;
                }
            }
        }

        LoadReport {
            items,
            corrupted_count,
            recovered_with_backup,
            fault,
        }
    }

    /// 原子写盘（写 `.tmp` 后替换目标文件，熔断态下直接短路拒绝写入）。
    pub fn save(&self, items: &[T]) -> io::Result<()> {
        if self.has_read_fault() {
            return Ok(());
        }
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.has_read_fault() {
            return Ok(());
        }

        if let Some(parent) = self.file_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut buf = String::with_capacity(items.len().saturating_mul(128));
        for item in items {
            let line = serde_json::to_string(item)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            buf.push_str(&line);
            buf.push_str("\r\n");
        }

        let write_res = (|| -> io::Result<()> {
            fs::write(&self.tmp_file_path, buf.as_bytes())?;
            atomic_replace(&self.tmp_file_path, &self.file_path)
        })();

        // 清理可能残留的 .tmp 临时文件
        let _ = fs::remove_file(&self.tmp_file_path);
        write_res
    }
}

/// 原子替换目标文件（Windows 上通过 `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)` 原子覆盖）。
fn atomic_replace(tmp_path: &Path, target_path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        use windows::core::PCWSTR;

        let src: Vec<u16> = OsStr::new(tmp_path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let dst: Vec<u16> = OsStr::new(target_path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            MoveFileExW(
                PCWSTR(src.as_ptr()),
                PCWSTR(dst.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
            .map_err(|e| io::Error::other(e.to_string()))?;
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        fs::rename(tmp_path, target_path)
    }
}

/// 检查并恢复上次非正常退出残留的 `.session.diag`，恢复后立即删除原文件（存储层磁盘 IO）。
pub fn recover_and_remove_session_diag(session_diag_path: &Path) -> Option<String> {
    let raw = fs::read(session_diag_path).ok()?;
    let _ = fs::remove_file(session_diag_path);
    parse_session_diag_bytes(&raw)
}

/// 向 `crash.log` 追加内容；若写入前主文件大小超过 `max_bytes`，先原子轮转覆盖为 `crash.old.log`。
pub fn append_crash_log_with_rotation(
    crash_log_path: &Path,
    old_crash_log_path: &Path,
    content: &str,
    max_bytes: u64,
) -> io::Result<()> {
    if let Some(parent) = crash_log_path.parent() {
        fs::create_dir_all(parent)?;
    }

    if let Ok(meta) = fs::metadata(crash_log_path)
        && meta.len() > max_bytes
    {
        atomic_replace(crash_log_path, old_crash_log_path)?;
    }

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(crash_log_path)?;
    file.write_all(content.as_bytes())?;
    file.flush()
}

struct DebouncedState<T> {
    pending: Option<Vec<T>>,
    deadline: Option<Instant>,
    shutdown: bool,
}

/// 支持高频防抖合并与 `flush()` 立即同步落盘的 JSONL 存储封装。
///
/// 使用单惰性常驻防抖工作线程 + 统一 `write_lock` 串行化异步落盘与 `save_sync`/`flush`，
/// 避免高频创建线程，并彻底消除旧快照乱序覆写新数据的竞态。
pub struct DebouncedJsonLinesStorage<T>
where
    T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
{
    inner: Arc<JsonLinesStorage<T>>,
    state: Arc<(Mutex<DebouncedState<T>>, Condvar)>,
    write_lock: Arc<Mutex<()>>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
    last_write_ok: Arc<AtomicBool>,
    disposed: AtomicBool,
}

impl<T> DebouncedJsonLinesStorage<T>
where
    T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
{
    pub fn new(file_path: impl Into<PathBuf>, enable_fault_protection: bool) -> Self {
        Self {
            inner: Arc::new(JsonLinesStorage::new(file_path, enable_fault_protection)),
            state: Arc::new((
                Mutex::new(DebouncedState {
                    pending: None,
                    deadline: None,
                    shutdown: false,
                }),
                Condvar::new(),
            )),
            write_lock: Arc::new(Mutex::new(())),
            worker: Mutex::new(None),
            last_write_ok: Arc::new(AtomicBool::new(true)),
            disposed: AtomicBool::new(false),
        }
    }

    fn ensure_worker_started(&self) {
        let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_some() {
            return;
        }
        let inner = Arc::clone(&self.inner);
        let state = Arc::clone(&self.state);
        let write_lock = Arc::clone(&self.write_lock);
        let last_write_ok = Arc::clone(&self.last_write_ok);
        let handle = thread::spawn(move || {
            let (lock, cvar) = &*state;
            loop {
                {
                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if st.shutdown && st.pending.is_none() {
                            return;
                        }
                        match st.deadline {
                            None => {
                                if st.shutdown {
                                    return;
                                }
                                st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
                            }
                            Some(dl) => {
                                let now = Instant::now();
                                if st.shutdown || now >= dl {
                                    break;
                                }
                                let (next_st, _) = cvar
                                    .wait_timeout(st, dl - now)
                                    .unwrap_or_else(|e| e.into_inner());
                                st = next_st;
                            }
                        }
                    }
                }

                // 严格按 write_lock -> state 顺序获取快照并落盘，确保绝不乱序覆盖 save_sync/flush
                let _io_guard = write_lock.lock().unwrap_or_else(|e| e.into_inner());
                let snapshot = {
                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                    let ready = st.shutdown
                        || st.deadline.is_some_and(|dl| Instant::now() >= dl);
                    if ready {
                        st.deadline = None;
                        st.pending.take()
                    } else {
                        None
                    }
                };
                if let Some(data) = snapshot {
                    last_write_ok.store(inner.save(&data).is_ok(), Ordering::Release);
                }
            }
        });
        *guard = Some(handle);
    }

    pub fn load(&self) -> LoadReport<T> {
        self.inner.load()
    }

    pub fn has_read_fault(&self) -> bool {
        self.inner.has_read_fault()
    }

    pub fn save_sync(&self, items: &[T]) -> io::Result<()> {
        let _io_guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (lock, cvar) = &*self.state;
        {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.pending = None;
            st.deadline = None;
            cvar.notify_all();
        }
        let res = self.inner.save(items);
        self.last_write_ok.store(res.is_ok(), Ordering::Release);
        res
    }

    /// 入队异步防抖写盘；重复调用自动覆盖旧快照并重新计时。
    pub fn queue_save(&self, items: Vec<T>, debounce_ms: u64) {
        if self.disposed.load(Ordering::Acquire) || self.inner.has_read_fault() {
            return;
        }
        self.ensure_worker_started();
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        if st.shutdown {
            return;
        }
        st.pending = Some(items);
        st.deadline = Some(Instant::now() + Duration::from_millis(debounce_ms));
        cvar.notify_all();
    }

    /// 取消挂起定时器并立即将最新待写快照同步落盘。
    pub fn flush(&self) -> io::Result<()> {
        let _io_guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (lock, cvar) = &*self.state;
        let snapshot = {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.deadline = None;
            let data = st.pending.take();
            cvar.notify_all();
            data
        };
        if let Some(data) = snapshot {
            let res = self.inner.save(&data);
            self.last_write_ok.store(res.is_ok(), Ordering::Release);
            res?;
        } else if !self.last_write_ok.load(Ordering::Acquire) {
            return Err(io::Error::other("前序防抖写盘失败"));
        }
        Ok(())
    }
}

impl<T> Drop for DebouncedJsonLinesStorage<T>
where
    T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
{
    fn drop(&mut self) {
        let _ = self.flush();
        self.disposed.store(true, Ordering::Release);
        let (lock, cvar) = &*self.state;
        {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.shutdown = true;
            cvar.notify_all();
        }
        if let Ok(mut w) = self.worker.lock()
            && let Some(handle) = w.take()
        {
            let _ = handle.join();
        }
    }
}

/// 统一配置文件管理器（对齐 C# `Common/SettingsManager.cs`：支持旧版 `settings.json` 迁移与读熔断）。
pub struct SettingsStore {
    settings_jsonl_path: PathBuf,
    legacy_json_path: PathBuf,
    storage: JsonLinesStorage<AppSettings>,
}

impl SettingsStore {
    pub fn new(settings_jsonl_path: impl Into<PathBuf>, legacy_json_path: impl Into<PathBuf>) -> Self {
        let settings_jsonl_path = settings_jsonl_path.into();
        let legacy_json_path = legacy_json_path.into();
        let storage = JsonLinesStorage::new(settings_jsonl_path.clone(), true);
        Self {
            settings_jsonl_path,
            legacy_json_path,
            storage,
        }
    }

    pub fn has_read_fault(&self) -> bool {
        self.storage.has_read_fault()
    }

    /// 加载配置：优先 `settings.jsonl`（权限/占用异常严格进入熔断），其次迁移旧版 `settings.json`（保留旧文件），均无则落盘默认配置。
    pub fn load(&self) -> (AppSettings, Option<ReadFaultKind>) {
        match fs::read_to_string(&self.settings_jsonl_path) {
            Ok(raw) => {
                let (items, corrupted) = parse_jsonl_lines::<AppSettings>(&raw);
                if let Some(first) = items.into_iter().next() {
                    return (first, None);
                }
                if corrupted > 0 {
                    self.storage.mark_read_fault();
                    return (AppSettings::default(), Some(ReadFaultKind::AllLinesCorrupted));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(_) => {
                self.storage.mark_read_fault();
                return (AppSettings::default(), Some(ReadFaultKind::IoError));
            }
        }

        // settings.jsonl 不存在或仅含空行：检查旧版 Data/settings.json 迁移（不删除旧文件）
        if let Ok(raw) = fs::read_to_string(&self.legacy_json_path)
            && let Ok(parsed) = serde_json::from_str::<AppSettings>(raw.trim_start_matches('\u{feff}'))
        {
            let _ = self.save(&parsed);
            return (parsed, None);
        }

        let defaults = AppSettings::default();
        let _ = self.save(&defaults);
        (defaults, None)
    }

    /// 纯只读加载配置（供第二实例提示窗读取主题等，绝不创建目录或写盘，避免与主实例竞态）。
    pub fn load_readonly(&self) -> AppSettings {
        if let Ok(raw) = fs::read_to_string(&self.settings_jsonl_path) {
            let (items, _) = parse_jsonl_lines::<AppSettings>(&raw);
            if let Some(first) = items.into_iter().next() {
                return first;
            }
        }
        if let Ok(raw) = fs::read_to_string(&self.legacy_json_path)
            && let Ok(parsed) =
                serde_json::from_str::<AppSettings>(raw.trim_start_matches('\u{feff}'))
        {
            return parsed;
        }
        AppSettings::default()
    }

    /// 0ms 同步原子写盘 `settings.jsonl`（熔断态自动拒绝覆写）。
    pub fn save(&self, settings: &AppSettings) -> io::Result<()> {
        self.storage.save(std::slice::from_ref(settings))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::breadcrumbs::{BreadcrumbRing, MAX_CRASH_LOG_BYTES};
    use crate::domain::model::TodoItem;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "winkit_jsonl_{}_{}_{}",
            tag,
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn creates_empty_file_on_first_load_and_handles_partial_corruption_with_backup() {
        let dir = make_temp_dir("partial");
        let path = dir.join("todos.jsonl");
        let store = JsonLinesStorage::<TodoItem>::new(&path, true);

        let r0 = store.load();
        assert!(r0.items.is_empty());
        assert!(path.is_file());
        assert!(!store.has_read_fault());

        let mixed = "\u{feff}{\"Id\":\"1\",\"Title\":\"有效待办\",\"CreatedAt\":\"2026-11-26T10:00:00+08:00\",\"Order\":0}\r\n{corrupt_json\r\n";
        fs::write(&path, mixed.as_bytes()).unwrap();

        let r1 = store.load();
        assert_eq!(r1.items.len(), 1);
        assert_eq!(r1.items[0].title, "有效待办");
        assert_eq!(r1.corrupted_count, 1);
        assert!(r1.recovered_with_backup);
        assert!(!store.has_read_fault());
        assert!(dir.join("todos.jsonl.corrupt.bak").is_file());

        store.save(&r1.items).unwrap();
        let r2 = store.load();
        assert_eq!(r2.items.len(), 1);
        assert_eq!(r2.corrupted_count, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn triggers_read_fault_circuit_breaker_on_all_corrupted_lines_and_io_error() {
        let dir = make_temp_dir("all_corrupt");
        let path = dir.join("todos.jsonl");
        let original = "NOT_JSON_LINE_1\r\nNOT_JSON_LINE_2\r\n";
        fs::write(&path, original).unwrap();

        let store = JsonLinesStorage::<TodoItem>::new(&path, true);
        let report = store.load();
        assert!(report.items.is_empty());
        assert_eq!(report.fault, Some(ReadFaultKind::AllLinesCorrupted));
        assert!(store.has_read_fault());

        store.save(&[]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);

        // 目录路径冒充文件路径模拟非 NotFound IO 读取异常，必须触发 IoError 熔断且绝不覆写
        let io_dir_path = dir.join("locked_as_dir");
        fs::create_dir_all(&io_dir_path).unwrap();
        let io_store = JsonLinesStorage::<TodoItem>::new(&io_dir_path, true);
        let io_report = io_store.load();
        assert_eq!(io_report.fault, Some(ReadFaultKind::IoError));
        assert!(io_store.has_read_fault());

        let settings_io = SettingsStore::new(&io_dir_path, dir.join("settings.json"));
        let (_, sfault) = settings_io.load();
        assert_eq!(sfault, Some(ReadFaultKind::IoError));
        assert!(settings_io.has_read_fault());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrates_legacy_settings_json_without_deleting_old_file() {
        let dir = make_temp_dir("migrate_settings");
        let jsonl_path = dir.join("settings.jsonl");
        let old_json_path = dir.join("settings.json");

        let legacy = "\u{feff}{\"ThemeMode\":\"Dark\",\"WindowOpacity\":80,\"HotkeyTodoTopToggle\":\"Alt+T\"}";
        fs::write(&old_json_path, legacy).unwrap();

        let mgr = SettingsStore::new(&jsonl_path, &old_json_path);
        let (loaded, fault) = mgr.load();
        assert!(fault.is_none());
        assert_eq!(loaded.theme_mode, "Dark");
        assert_eq!(loaded.window_opacity, 80);
        assert_eq!(loaded.hotkey_todo_top_toggle, "Alt+T");
        assert_eq!(loaded.paste_max_items, 300);
        assert!(jsonl_path.is_file());
        assert!(old_json_path.is_file(), "迁移不得删除旧 settings.json");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn debounced_storage_coalesces_writes_and_flushes_synchronously() {
        let dir = make_temp_dir("debounce");
        let path = dir.join("todos.jsonl");
        let store = DebouncedJsonLinesStorage::<TodoItem>::new(&path, true);

        let item1 = vec![TodoItem {
            id: "1".into(),
            title: "第一版".into(),
            created_at: "2026-11-26T10:00:00+08:00".into(),
            order: 0,
            is_completed: false,
        }];
        let item2 = vec![TodoItem {
            id: "1".into(),
            title: "最终合并版".into(),
            created_at: "2026-11-26T10:00:00+08:00".into(),
            order: 0,
            is_completed: false,
        }];

        store.queue_save(item1, 500);
        store.queue_save(item2, 500);
        store.flush().unwrap();

        let loaded = store.load();
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.items[0].title, "最终合并版");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn debounced_old_snapshot_never_overwrites_newer_save_sync() {
        let dir = make_temp_dir("debounce_race");
        let path = dir.join("todos.jsonl");
        let store = DebouncedJsonLinesStorage::<TodoItem>::new(&path, true);

        let stale = vec![TodoItem {
            id: "1".into(),
            title: "过期旧快照".into(),
            created_at: "2026-11-27T10:00:00+08:00".into(),
            order: 0,
            is_completed: false,
        }];
        let latest = vec![TodoItem {
            id: "2".into(),
            title: "最新同步版本".into(),
            created_at: "2026-11-27T10:00:01+08:00".into(),
            order: 0,
            is_completed: false,
        }];

        store.queue_save(stale, 30);
        store.save_sync(&latest).unwrap();
        thread::sleep(Duration::from_millis(80));

        let loaded = store.load();
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.items[0].title, "最新同步版本");

        drop(store);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_load_readonly_never_creates_file() {
        let dir = make_temp_dir("readonly_settings");
        let jsonl_path = dir.join("settings.jsonl");
        let old_json_path = dir.join("settings.json");

        let mgr = SettingsStore::new(&jsonl_path, &old_json_path);
        let loaded = mgr.load_readonly();
        assert_eq!(loaded.theme_mode, "System");
        assert!(!jsonl_path.exists(), "load_readonly 不得创建 settings.jsonl");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recovers_abnormal_session_diag_and_rotates_crash_log_atomically() {
        let dir = make_temp_dir("diag_io");
        let diag_path = dir.join(".session.diag");
        let crash_path = dir.join("crash.log");
        let old_path = dir.join("crash.old.log");

        let mut ring = BreadcrumbRing::new("2026-11-27 10:00:00.000", 888, "3.0.0");
        ring.push("10:00:02.500", 3, "Clipboard", "捕获新文本 (Len=12)");
        let buf = ring.serialize_session_buffer("2026-11-27 10:00:02.500");
        fs::write(&diag_path, buf).unwrap();

        let recovered = recover_and_remove_session_diag(&diag_path).expect("应成功恢复会话内容");
        assert!(recovered.contains("PID: 888"));
        assert!(!diag_path.exists());
        assert!(recover_and_remove_session_diag(&diag_path).is_none());

        let oversized = vec![b'A'; (MAX_CRASH_LOG_BYTES as usize) + 1];
        fs::write(&crash_path, &oversized).unwrap();
        append_crash_log_with_rotation(&crash_path, &old_path, "ENTRY-1\r\n", MAX_CRASH_LOG_BYTES)
            .unwrap();
        assert_eq!(fs::metadata(&old_path).unwrap().len(), MAX_CRASH_LOG_BYTES + 1);
        assert_eq!(fs::read_to_string(&crash_path).unwrap(), "ENTRY-1\r\n");

        let second_oversized = vec![b'B'; (MAX_CRASH_LOG_BYTES as usize) + 10];
        fs::write(&crash_path, &second_oversized).unwrap();
        append_crash_log_with_rotation(&crash_path, &old_path, "ENTRY-2\r\n", MAX_CRASH_LOG_BYTES)
            .unwrap();
        assert_eq!(fs::metadata(&old_path).unwrap().len(), MAX_CRASH_LOG_BYTES + 10);
        assert_eq!(fs::read_to_string(&crash_path).unwrap(), "ENTRY-2\r\n");

        let _ = fs::remove_dir_all(&dir);
    }
}
