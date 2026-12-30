# IDORIS-05：手动交付内存额度（已废弃）

> **该流程已删除，本文不再是有效的操作手册。**
>
> 旧的手动步骤（`agent24 hw idoris-env` 导出内存额度、用户手动启动 iDoris、手动连接 oMLX / 选择候选引擎）已随 iDoris 切换到内核通用组件机制一并删除：**该步骤已由 iDoris 自动完成**。iDoris 现在是由内核通用机制管理的常驻组件（组件 id `idoris`），是必装核心：随 Mac 安装包附带，内核启动后自动安装并拉起；iDoris v0.8.1 首次启动时自己发现本机 oMLX 并完成配置。
>
> 现在的管理入口是通用组件命令：`agent24 components list [--json]`（状态、版本、能力；未就绪时带原因）、`agent24 components install idoris`、`agent24 components start idoris`、`agent24 components stop idoris`。
>
> 本文原文仅描述已删除的手动流程，保留文件名仅为避免旧链接失效；如需查阅当年的设计背景，见 `docs/agent/IDORIS-LAUNCHER-DESIGN.md`（已冻结的历史设计记录）。
