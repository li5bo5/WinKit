# Issue Tracker: Local Markdown

本仓库的规格说明（Spec）、寻路地图（Map）与工单（Tickets）以本地 Markdown 文件形式存放在 `.scratch/` 目录下。

## 目录与文件约定

- **单特性/战役目录**：`.scratch/<effort-slug>/`
- **技术规格书（Spec）**：`.scratch/<effort-slug>/spec.md`
- **子工单文件**：`.scratch/<effort-slug>/issues/<NN>-<slug>.md`（从 `01` 起按依赖顺序编号，每单独立成文）
- **调研与原型文档**：`.scratch/<effort-slug>/research/<NN>-<slug>.md`
- **分诊状态**：记录在工单文件顶部 `Status:` 行（标准取值见 [`triage-labels.md`](triage-labels.md)）
- **讨论记录**：追加在工单文件底部 `## Comments` 标题下

## Wayfinding 操作规范（供 `/wayfinder` 调用）

- **Map（地图）**：`.scratch/<effort-slug>/map.md`，仅承载终点、全局约束、已决索引、战争迷雾与范围外条目。
- **Child Ticket（子决策工单）**：`.scratch/<effort-slug>/issues/<NN>-<slug>.md`。顶部包含元数据块：
  - `Type: research | prototype | grilling | task`
  - `Status: open | claimed | resolved | out-of-scope`
  - `Blocked by: None` 或前置工单编号列表（如 `01, 02`）
- **Frontier（可执行前沿）**：扫描 `issues/` 目录中满足 `Status: open` 且所有 `Blocked by` 工单均为 `Status: resolved` 的文件，按编号升序取首个工单。
- **Claim（认领）**：开始处理工单前，先将其 `Status:` 改为 `claimed` 并保存。
- **Resolve（结单）**：在工单底部 `## Answer` 标题下写入结论与资产链接，将 `Status:` 改为 `resolved`，并在 `map.md` 的 `## Decisions so far` 追加一行摘要指针（`- [工单标题](相对路径): 一句话结论`）。
