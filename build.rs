use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/PTD.ico");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");

    // 仅在 Windows 目标平台编译并嵌入 Win32 资源
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("缺少 CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("缺少 OUT_DIR"));
    let ico_path = manifest_dir.join("assets").join("PTD.ico");
    assert!(
        ico_path.is_file(),
        "未找到应用图标文件: {}",
        ico_path.display()
    );

    let pkg_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "3.0.0".to_string());
    let display_ver = pkg_version.strip_suffix(".0").unwrap_or(&pkg_version);
    let (major, minor, patch) = parse_semver(&pkg_version);
    let version_commas = format!("{major},{minor},{patch},0");
    let version_dots = format!("{major}.{minor}.{patch}.0");

    // 1. 生成 PerMonitorV2 应用程序清单
    let app_manifest_path = out_dir.join("winkit.manifest");
    let app_manifest_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="{version_dots}" processorArchitecture="*" name="li5bo5.WinKit" type="win32"/>
  <description>WinKit</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#
    );
    fs::write(&app_manifest_path, app_manifest_xml.as_bytes()).expect("写入 winkit.manifest 失败");

    // 2. 生成零头文件依赖的 UTF-16LE 资源脚本（主图标 ID=1、PerMonitorV2 清单、版本信息）
    let rc_path = out_dir.join("winkit.rc");
    let res_path = out_dir.join("winkit.res");
    let ico_rc = escape_rc_path(&ico_path);
    let manifest_rc = escape_rc_path(&app_manifest_path);

    let rc_script = format!(
        r#"1 ICON "{ico_rc}"
1 24 "{manifest_rc}"

1 VERSIONINFO
FILEVERSION {version_commas}
PRODUCTVERSION {version_commas}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "080404B0"
        BEGIN
            VALUE "CompanyName", "li5bo5\0"
            VALUE "FileDescription", "WinKit\0"
            VALUE "FileVersion", "{display_ver}\0"
            VALUE "InternalName", "WinKit\0"
            VALUE "LegalCopyright", "Copyright (C) 2026 li5bo5\0"
            VALUE "OriginalFilename", "WinKit.exe\0"
            VALUE "ProductName", "WinKit\0"
            VALUE "ProductVersion", "{display_ver}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0804, 1200
    END
END
"#
    );
    write_utf16le_with_bom(&rc_path, &rc_script);

    // 3. 调用 Windows SDK rc.exe 编译为 .res 并向二进制链接阶段注入
    let rc_exe = find_rc_exe().expect("未在 PATH 或 Windows SDK 中找到 rc.exe");
    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .expect("启动 rc.exe 失败");
    assert!(
        status.success(),
        "rc.exe 编译资源失败，退出码: {:?}",
        status.code()
    );

    // 仅对可执行二进制注入 .res，避免干扰单元测试产物
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}

fn parse_semver(ver: &str) -> (u16, u16, u16) {
    let core = ver.split('-').next().unwrap_or(ver);
    let mut parts = core.split('.');
    let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (major, minor, patch)
}

fn escape_rc_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "\\\\")
}

fn write_utf16le_with_bom(path: &Path, text: &str) {
    let mut bytes = Vec::with_capacity(2 + text.len() * 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    fs::write(path, bytes).expect("写入 UTF-16LE .rc 文件失败");
}

fn find_rc_exe() -> Option<PathBuf> {
    // 优先尝试 PATH 中的 rc.exe
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let arch_dir = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86") => "x86",
        Ok("aarch64") => "arm64",
        _ => "x64",
    };

    // 扫描 Windows Kits 10 SDK 目录（按版本号字符串降序取最新）
    let mut sdk_roots = Vec::new();
    if let Ok(sdk_dir) = env::var("WindowsSdkDir") {
        sdk_roots.push(PathBuf::from(sdk_dir).join("bin"));
    }
    sdk_roots.push(PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin"));
    sdk_roots.push(PathBuf::from(r"C:\Program Files\Windows Kits\10\bin"));

    for bin_root in sdk_roots {
        if let Ok(entries) = fs::read_dir(&bin_root) {
            let mut versions: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_dir())
                .collect();
            versions.sort();
            versions.reverse();
            for ver_dir in versions {
                let candidate = ver_dir.join(arch_dir).join("rc.exe");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        let direct = bin_root.join(arch_dir).join("rc.exe");
        if direct.is_file() {
            return Some(direct);
        }
    }

    None
}
