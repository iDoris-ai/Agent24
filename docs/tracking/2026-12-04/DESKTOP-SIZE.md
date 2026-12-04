# 桌面体积和首屏预算

2026-12-04 在 Apple Silicon 笔记本检查正式版 Agent24 0.7.2。安装包用 DMG 的文件大小，安装后用 macOS 的 `du -sk`，渲染资源读取安装包内 app.asar 的文件长度。

| 测量对象 | 0.7.2 基线 |
|---|---:|
| macOS ARM64 DMG | 约 137 MiB |
| 已安装应用 | 约 332 MiB |
| Contents/Frameworks（含 Electron） | 约 232 MiB |
| Resources/backend（agent24、agent24d） | 约 55 MiB |
| 首屏入口 JavaScript | 1,060,011 字节 |
| 首屏样式 | 123,442 字节 |

**安装体积。** Frameworks 占已安装体积约 70%。本机 Qwen 权重存储在应用外。下一份正式构建应按相同口径比较，单列 Chromium、Rust 二进制和能力包。对可独立下载的包，先验证离线首启和按需安装流程，保留首启必需的后端。

**首屏负担。** 当前发布产物把渲染 JS 打成一个入口，App 静态导入模型、设置、知识库、文档等页面。先按需导入设置和模型管理页，测首次菜单可点击与首次进入相应页面的耗时，再决定是否继续拆分。保持常驻聊天的对话状态。daemon 的健康时间、组件就绪时间与窗口首次可交互分开采样；关闭 oMLX 自启、减少空闲轮询可以单独核验。用户尚未打开模型功能时无需加载 27B。

**小体积桌面框架。** Pake 适合把网站包装成使用系统 WebView 的桌面应用。Agent24 的窗口、preload IPC、托盘、凭据及本地 daemon 生命周期都依赖 Electron。换壳需要移植这些入口。若安装预算需要迁移，建议先用 Tauri 做独立原型，验收启动 daemon、发一条真实聊天、安全访问一个本地文档及恢复窗口，再测整个应用的安装体积。Electrobun 也可用于这类原型。仅更换 Electron Packager 通常仍然需要随包分发 Electron 运行时。[Pake](https://github.com/tw93/Pake) · [Tauri 架构](https://v2.tauri.app/concept/architecture/) · [Electrobun](https://github.com/blackboardsh/electrobun) · [Electron Packager](https://github.com/electron/packager)
