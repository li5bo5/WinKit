# 0001. 采用 Rust + 纯原生 DirectComposition / Direct2D / DirectWrite 图形栈

Status: accepted

WinKit v3.0 采用 `Rust`（通过 `windows-rs`）直接调用 Windows 10/11 系统内置的 `Win32`、`DirectComposition`、`Direct2D`、`DirectWrite`、`WIC` 与 `CNG BCrypt` 子系统完成全部窗口合成、矢量绘制、文本排版、图像编解码与哈希计算，不引入跨平台 GUI 框架或第三方重型图像库。

## Considered Options

- **现有 `.NET 8 + WPF + WinForms`**：不支持 NativeAOT 裁剪，免装包解压达 140.6 MB；`AllowsTransparency` 分层窗口存在 GPU 回读开销，常驻内存 60~120 MB。
- **Rust + Tauri v2 (WebView2)**：Edge Chromium 多进程内核在常驻桌面透明窗口场景下占用 90~200 MB+ 内存，违背低内存目标。
- **Rust + 跨平台 GPU 框架（Slint / Iced / GPUI）**：捆绑独立图形引擎（Skia / wgpu）增加数 MB 体积及每窗口 30~150 MB 显卡驱动上下文开销，且 `winit` 抽象层妨碍对 `Progman` 桌面驻留、`WS_EX_NOACTIVATE` 无焦点唤出与 `WM_MOUSEACTIVATE` 的精细控制。

## Consequences

- 图形、字体、图像与密码学动态库 100% 复用操作系统常驻共享 DLL，单文件零依赖 `WinKit.exe` 可压至 1~2 MB 量级，发布形态合并为单一绿色免装包。
- 配合分级驻留策略（隐藏窗口释放交换链与 `ID2D1Bitmap` 缩略图池，低频弹窗关闭即销毁句柄），后台常驻工作集可压至 10 MB 量级。
- 窗口采用**纯半透明无毛玻璃**合成（DirectComposition 预乘 Alpha + 主题不透明度曲线），避免 DWM 高斯模糊带来的合成开销与拖拽延迟；Win11 启用 `DWMWCP_ROUND` 硬件圆角与暗色边框提示，Win10 自动使用 DirectComposition 裁剪圆角。
