# Agent24 <VERSION> 版本说明（草稿）

> 草稿状态：版本号待定，用 `<VERSION>` 占位；PR 号与最终措辞在发布时再补。本文只写已确认的事实。

## 中文

本版把内核与模块的关系统一到一套标准：模块按锁和清单加载，内核里不再有针对单个模块的专用代码（iDoris 已切换；Sin90、方舟、Open Design 此前已完成）。

- **iDoris 改由内核通用组件机制管理，成为必装核心**：iDoris 现在是常驻组件，随 Mac 安装包附带，内核启动后自动安装并拉起。iDoris v0.8.1 首次启动时自己发现本机 oMLX 并完成配置，不再有手动「连接 oMLX / 选择候选引擎」的步骤。
- **删除的命令**：`agent24 idoris status|engines|install|start|stop|candidates|connect` 与 `agent24 hw idoris-env` 不再存在。替代为通用组件命令：`agent24 components list [--json]`（查看状态、版本、能力；未就绪时带原因）、`agent24 components install <id>`、`agent24 components start <id>`、`agent24 components stop <id>`；iDoris 的组件 id 是 `idoris`。
- **删除的内核接口**：`/api/v1/idoris/*` 不再存在。替代为 `GET /api/v1/components` 与 `POST /api/v1/components/{id}/install|start|stop`。模型相关接口不变，仍是 `/api/v1/models`、`PUT /api/v1/models/default`、`/api/v1/models/recommendation`、`/api/v1/models/local`。
- **环境变量统一**：`AGENT24_IDORIS_BUNDLE` 废弃，统一为 `AGENT24_BUNDLED_COMPONENTS`。
- **请求体字段改名**：`idoris_headroom_confirmed` 改为 `headroom_confirmed`（旧字段名兼容一版）。
- **发布范围**：本版只提供 Mac 安装包；Linux 不提供预编译包，请按仓库中的自行构建指南（`docs/BUILD-LINUX.md`）自行构建。

**嵌入模型**：随包的 iDoris v0.8.1 在本机已有 `bge-m3-mlx-fp16` 时首次启动自动绑定；本机没有这个模型时，记忆的向量召回与本地知识库的嵌入不可用，对话不受影响。

## English

This release unifies the kernel–module relationship under one standard: modules are loaded according to their locks and manifests, and the kernel no longer contains code dedicated to any single module (iDoris has switched; Sin90, Ark, and Open Design completed this earlier).

- **iDoris is now managed by the kernel's generic component mechanism and is a required core component**: it ships as a resident component bundled with the Mac installer, and is installed and launched automatically once the kernel starts. On first launch, iDoris v0.8.1 discovers the local oMLX itself and completes configuration — there is no longer a manual "connect oMLX / pick a candidate engine" step.
- **Removed commands**: `agent24 idoris status|engines|install|start|stop|candidates|connect` and `agent24 hw idoris-env` no longer exist. Use the generic component commands instead: `agent24 components list [--json]` (status, version, capabilities; includes a reason when not ready), `agent24 components install <id>`, `agent24 components start <id>`, `agent24 components stop <id>`. The component id for iDoris is `idoris`.
- **Removed kernel endpoints**: `/api/v1/idoris/*` no longer exists. Use `GET /api/v1/components` and `POST /api/v1/components/{id}/install|start|stop` instead. Model-related endpoints are unchanged: `/api/v1/models`, `PUT /api/v1/models/default`, `/api/v1/models/recommendation`, `/api/v1/models/local`.
- **Environment variable unified**: `AGENT24_IDORIS_BUNDLE` is deprecated; use `AGENT24_BUNDLED_COMPONENTS`.
- **Request body field renamed**: `idoris_headroom_confirmed` is now `headroom_confirmed` (the old field name remains accepted for one release).
- **Release scope**: this release provides Mac packages only. No prebuilt Linux packages are provided; please build from source following the guide in the repository (`docs/BUILD-LINUX.md`).

**Embedding model**: the bundled iDoris v0.8.1 binds `bge-m3-mlx-fp16` automatically on first launch when that model is already on the machine. Without it, vector recall in memory and embeddings for the local knowledge base are unavailable; chat is unaffected.
