# 0003. 100% 原地兼容既有 Data 目录与 JSONL 存储契约

Status: accepted

WinKit v3.0 原地读写与 C# v2.11.4 一致的绿色便携路径（`Data/settings.jsonl`、`todos.jsonl`、`recycle_bin.jsonl`、`clipboard.jsonl`、`phrases.jsonl`、`Data/clipboard/images/`、`Data/clipboard/thumbnails/`、`.bak` 自愈备份、`crash.log`）、PascalCase JSON 字段命名、单实例互斥体名称（`WinKit_SingleInstance_Mutex_li5bo5`）及开机自启注册表项（`HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Run\WinKit`）。

## Considered Options

- **迁移至 SQLite 单库或重命名 camelCase 字段**：需编写一次性数据迁移逻辑，且破坏用户在新旧版本二进制之间随时回退的能力。

## Consequences

- 老用户直接用新版单文件 `WinKit.exe` 覆盖旧版即可零迁移继承全部待办、回收站、剪贴板图文记录、短语库与快捷键偏好，且支持无损回退。
- Rust 数据模型通过 `serde` 精确对齐 C# 既有字段名、默认值与时间格式，并延续防抖落盘与熔断保护策略。
