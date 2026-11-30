use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// 绿色便携数据与文件路径管理器（对齐 C# `Common/AppPaths.cs`）。
///
/// 所有路径默认相对于可执行文件所在目录的 `Data/` 子目录；
/// 单元测试可通过 [`AppPaths::from_base_dir`] 注入临时目录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    base_dir: PathBuf,
}

impl AppPaths {
    /// 基于当前可执行文件所在目录构造路径管理器。
    pub fn from_current_exe() -> io::Result<Self> {
        let exe_path = std::env::current_exe()?;
        let base_dir = exe_path
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "无法解析可执行文件父目录"))?;
        Ok(Self { base_dir })
    }

    /// 基于指定基目录构造路径管理器（用于测试或自定义工作目录）。
    pub fn from_base_dir(base_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: base_dir.into(),
        }
    }

    /// 应用程序数据根目录（`Data`）。
    pub fn app_data(&self) -> PathBuf {
        self.base_dir.join("Data")
    }

    /// 待办事项持久化路径（`Data/todos.jsonl`）。
    pub fn todos(&self) -> PathBuf {
        self.app_data().join("todos.jsonl")
    }

    /// 待办回收站持久化路径（`Data/recycle_bin.jsonl`）。
    pub fn recycle_bin(&self) -> PathBuf {
        self.app_data().join("recycle_bin.jsonl")
    }

    /// 剪贴板历史持久化路径（`Data/clipboard.jsonl`）。
    pub fn clipboard(&self) -> PathBuf {
        self.app_data().join("clipboard.jsonl")
    }

    /// 常用短语持久化路径（`Data/phrases.jsonl`）。
    pub fn phrases(&self) -> PathBuf {
        self.app_data().join("phrases.jsonl")
    }

    /// 剪贴板原图缓存目录（`Data/clipboard/images`）。
    pub fn clipboard_images_dir(&self) -> PathBuf {
        self.app_data().join("clipboard").join("images")
    }

    /// 剪贴板缩略图缓存目录（`Data/clipboard/thumbnails`）。
    pub fn clipboard_thumbnails_dir(&self) -> PathBuf {
        self.app_data().join("clipboard").join("thumbnails")
    }

    /// 统一配置文件路径（`Data/settings.jsonl`）。
    pub fn settings(&self) -> PathBuf {
        self.app_data().join("settings.jsonl")
    }

    /// 旧版配置文件路径（`Data/settings.json`，用于自动迁移）。
    pub fn legacy_settings_json(&self) -> PathBuf {
        self.app_data().join("settings.json")
    }

    /// 全局异常崩溃日志路径（`Data/crash.log`）。
    pub fn crash_log(&self) -> PathBuf {
        self.app_data().join("crash.log")
    }

    /// 轮转后的历史崩溃日志路径（`Data/crash.old.log`）。
    pub fn old_crash_log(&self) -> PathBuf {
        self.app_data().join("crash.old.log")
    }

    /// 本次会话 16KB 内存映射诊断轨迹文件路径（`Data/.session.diag`）。
    pub fn session_diag(&self) -> PathBuf {
        self.app_data().join(".session.diag")
    }

    /// 确保 `Data`、`Data/clipboard/images`、`Data/clipboard/thumbnails` 三个目录存在。
    pub fn ensure_directories(&self) -> io::Result<()> {
        fs::create_dir_all(self.app_data())?;
        fs::create_dir_all(self.clipboard_images_dir())?;
        fs::create_dir_all(self.clipboard_thumbnails_dir())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::AppPaths;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn resolves_all_portable_paths_and_creates_directories() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("系统时间异常")
            .as_nanos();
        let temp_base = std::env::temp_dir().join(format!(
            "winkit_paths_test_{}_{}",
            std::process::id(),
            nanos
        ));

        let paths = AppPaths::from_base_dir(&temp_base);
        assert_eq!(paths.app_data(), temp_base.join("Data"));
        assert_eq!(paths.settings(), temp_base.join("Data").join("settings.jsonl"));
        assert_eq!(
            paths.legacy_settings_json(),
            temp_base.join("Data").join("settings.json")
        );
        assert_eq!(paths.todos(), temp_base.join("Data").join("todos.jsonl"));
        assert_eq!(
            paths.recycle_bin(),
            temp_base.join("Data").join("recycle_bin.jsonl")
        );
        assert_eq!(
            paths.clipboard(),
            temp_base.join("Data").join("clipboard.jsonl")
        );
        assert_eq!(paths.phrases(), temp_base.join("Data").join("phrases.jsonl"));
        assert_eq!(paths.crash_log(), temp_base.join("Data").join("crash.log"));
        assert_eq!(
            paths.old_crash_log(),
            temp_base.join("Data").join("crash.old.log")
        );
        assert_eq!(
            paths.session_diag(),
            temp_base.join("Data").join(".session.diag")
        );
        assert_eq!(
            paths.clipboard_images_dir(),
            temp_base.join("Data").join("clipboard").join("images")
        );
        assert_eq!(
            paths.clipboard_thumbnails_dir(),
            temp_base.join("Data").join("clipboard").join("thumbnails")
        );

        paths.ensure_directories().expect("创建数据目录失败");
        assert!(paths.app_data().is_dir());
        assert!(paths.clipboard_images_dir().is_dir());
        assert!(paths.clipboard_thumbnails_dir().is_dir());

        let _ = fs::remove_dir_all(&temp_base);
    }
}
