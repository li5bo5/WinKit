# 0002. 采用系统无窗口富文本服务（ITextServices2 + TXTBIT_D2DDWRITE）承载输入框

Status: accepted

全软件仅有的两处打字编辑控件（待办编辑对话框多行输入框、剪贴板顶部单行 9 字搜索框）采用 Windows 系统内置 `Msftedit.dll` 的 COM 无窗口富文本服务（`CreateTextServices` / `ITextServices2` + 自定义 `ITextHost`），开启 `TXTBIT_D2DDWRITE (0x0100_0000)` 并通过 `ITextServices2::TxDrawD2D` 直接绘制至宿主 Direct2D 表面。

## Considered Options

- **传统有句柄 Win32 `EDIT` / `RICHEDIT50W` 子窗口**：GDI 子窗口无法与 DirectComposition 预乘 Alpha 毛玻璃表面平滑合成，会产生黑底圆角撕裂与闪烁。
- **从零手写 UTF-16 文本缓冲区与 IMM32/TSF 输入法状态机**：在搜狗、微信、微软拼音等第三方中文输入法的内联预编辑（Pre-edit）、双向鼠标拖选、双击选词及撤销栈上存在大量长尾兼容风险。

## Consequences

- 零二进制体积增量即可获得系统原生的中文 IME 组词与候选框精准定位、光标选区及 `Ctrl+Z/X/C/V/A` 能力，且 100% 融入毛玻璃圆角画布。
- 鉴于 `windows 0.62.2` 元数据中 `ITextHost` / `ITextServices2` 的编译期 `IID` 为全零占位符，实现时通过 `GetProcAddress` 从 `msftedit.dll` 动态读取真实导出 GUID 并在手写 `#[repr(C)]` `ITextHost` 虚表中匹配 `QueryInterface`（详见 [`.scratch/v3-rust/research/02-windows-rs-com-apis.md`](../../.scratch/v3-rust/research/02-windows-rs-com-apis.md)）。
