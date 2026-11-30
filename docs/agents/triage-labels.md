# Triage Labels

工程技能统一使用以下五类标准分诊状态，写入本地工单顶部的 `Status:` 字段：

| 标准角色名 | 本仓状态值 | 含义 |
| :--- | :--- | :--- |
| `needs-triage` | `needs-triage` | 原始反馈或需求，待维护者评估 |
| `needs-info` | `needs-info` | 信息不足，等待补充澄清 |
| `ready-for-agent` | `ready-for-agent` | 规格与验收标准完备，可供智能体独立实现 |
| `ready-for-human` | `ready-for-human` | 需人类开发者介入操作或裁决 |
| `wontfix` | `wontfix` | 明确不予采纳或超出范围 |
