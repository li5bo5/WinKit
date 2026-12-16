use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    base_dir: PathBuf,
}

impl AppPaths {
    pub fn from_current_exe() -> io::Result<Self> {
        let exe_path = std::env::current_exe()?;
        let base_dir = exe_path
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "无法解析可执行文件父目录"))?;
        Ok(Self { base_dir })
    }

    pub fn from_base_dir(base_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: base_dir.into(),
        }
    }

    pub fn app_data(&self) -> PathBuf {
        self.base_dir.join("Data")
    }

    pub fn todos(&self) -> PathBuf {
        self.app_data().join("todos.jsonl")
    }

    pub fn recycle_bin(&self) -> PathBuf {
        self.app_data().join("recycle_bin.jsonl")
    }

    pub fn clipboard(&self) -> PathBuf {
        self.app_data().join("clipboard.jsonl")
    }

    pub fn phrases(&self) -> PathBuf {
        self.app_data().join("phrases.jsonl")
    }

    pub fn clipboard_images_dir(&self) -> PathBuf {
        self.app_data().join("clipboard").join("images")
    }

    pub fn clipboard_thumbnails_dir(&self) -> PathBuf {
        self.app_data().join("clipboard").join("thumbnails")
    }

    pub fn settings(&self) -> PathBuf {
        self.app_data().join("settings.jsonl")
    }

    pub fn legacy_settings_json(&self) -> PathBuf {
        self.app_data().join("settings.json")
    }

    pub fn crash_log(&self) -> PathBuf {
        self.app_data().join("crash.log")
    }

    pub fn old_crash_log(&self) -> PathBuf {
        self.app_data().join("crash.old.log")
    }

    pub fn session_diag(&self) -> PathBuf {
        self.app_data().join(".session.diag")
    }

    pub fn ensure_directories(&self) -> io::Result<()> {
        fs::create_dir_all(self.app_data())?;
        fs::create_dir_all(self.clipboard_images_dir())?;
        fs::create_dir_all(self.clipboard_thumbnails_dir())?;
        Ok(())
    }

    pub fn extract_png_filename(raw: &str) -> Option<&str> {
        let name = raw.trim().rsplit(['\\', '/']).next()?.trim();
        if name.len() <= 4 || name.contains("..") || name.contains(':') || name.contains('\0') {
            return None;
        }
        let is_png = Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"));
        is_png.then_some(name)
    }

    pub fn resolve_clipboard_image_path(&self, raw: &str) -> Option<PathBuf> {
        Self::extract_png_filename(raw).map(|name| self.clipboard_images_dir().join(name))
    }

    pub fn resolve_clipboard_thumb_path(&self, raw: &str) -> Option<PathBuf> {
        Self::extract_png_filename(raw).map(|name| self.clipboard_thumbnails_dir().join(name))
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

        assert_eq!(
            paths.resolve_clipboard_image_path(r"D:\OldDir\WinKit\Data\clipboard\images\a1b2.png"),
            Some(paths.clipboard_images_dir().join("a1b2.png"))
        );
        assert_eq!(
            paths.resolve_clipboard_thumb_path("Data/clipboard/thumbnails/a1b2_thumb.PNG"),
            Some(paths.clipboard_thumbnails_dir().join("a1b2_thumb.PNG"))
        );
        assert!(paths.resolve_clipboard_image_path(r"C:\Windows\System32\cmd.exe").is_none());
        assert!(paths.resolve_clipboard_image_path("../secret.png").is_some_and(|p| {
            p == paths.clipboard_images_dir().join("secret.png")
        }));
        assert!(AppPaths::extract_png_filename("..").is_none());
        assert!(AppPaths::extract_png_filename(".png").is_none());
        assert!(AppPaths::extract_png_filename("").is_none());

        let _ = fs::remove_dir_all(&temp_base);
    }
}
