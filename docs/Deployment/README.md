# Deployment —— Agent24 多平台发布计划

> 2026-09-30 立项。jason 已同意的顺序：① v0.5.1 macOS + Linux；② v0.6 Windows；③ 远程访问 → 移动端遥控。
> 本轮**只做规划**。Opus 评审一轮（CHANGES，4H/10M 已全部处置）后**冻结**，然后按下面的批次开工。
>
> **2026-12-29 更新（作者决定）**：此后所有发布都**不再包含 Linux 预编译产物**（命令行包、桌面 AppImage / deb、Open Design 的 Linux 组件包），`release-desktop.yml` 已删除，`release.yml` 只构建 macOS。Linux 用户按 [`../BUILD-LINUX.md`](../BUILD-LINUX.md) 自行构建；CI 仍在 Linux 上编译与测试。v0.7.15 及以前的发布带有 Linux 产物。下文 A3/A6 等 Linux 发布相关内容保留为历史记录。

| 文件 | 内容 |
|---|---|
| [`RESEARCH.md`](RESEARCH.md) | 现状实查（含 sidecar-host 线、daemon 单例锁）、各平台可行性、打包选型、风险 |
| [`TASKS.md`](TASKS.md) | A（现在就能做）/ B（Apple 账号到位后）/ C（依赖其他）三个阶段；每个任务写明依赖、执行者、规模、可证伪的验收；文末附评审处置表 |
| [`HYPHAE-NETWORK-DELIVERY.md`](HYPHAE-NETWORK-DELIVERY.md) | Hyphae 跨仓交付契约：标准包携带客户端，可选本机节点、离线包与服务器发行；当前缺口、双锁信任、安装/回滚、三种引导与验收。实现须等 Hyphae M1 发布门关闭，任务见 TASKS 的 DEP-HN 系列与既有 C8/C9；文档不代表交付完成 |

## 一句话结论

- **macOS 与 Linux 现在就能做**：主要是 CI 和打包工程，外加桌面端与 CLI 的 daemon 复用这一处真实代码改动。
- **Windows 需要一个里程碑**：进程外模块依赖 Unix socket 和 fd 继承。候选路线是 Windows AF_UNIX，再复用 sidecar-host 线的 ProcessKit。
- **iOS / Android 装不了完整版**：只能做遥控端，MVP 先做 PWA，前提是 daemon 支持远程访问。

## 三个阶段的评估

| 阶段 | 任务 | 外部依赖 | 规模 | 风险 | 产出 |
|---|---|---|---|---|---|
| **A 现在就能做** | A1 CI 加 macOS · A3 CLI 发布流水线 · A4 模块多平台包 · A5 daemon 复用 · A6 桌面端 Linux 包 · A7 Windows 设计 · A8 发布 | 无 | 7 个任务（其中 A4 跨两个仓库），约 1–1.5 周 | 中：Linux 的 AppImage 沙箱 / glibc，Intel 没有实机 | **v0.5.1**：CLI 覆盖 macOS arm64/x64 + Linux x64/arm64；桌面端 Linux AppImage + deb；**不发 macOS dmg** |
| **B 账号到位后** | B1 证书 · B2 dmg 签名与公证 · B3 CLI 和模块签名与公证 · B5 发布 | Apple 开发者账号 + jason 配置 Secrets | 4 个任务，账号到位后约 3–5 天 | 中：公证、嵌套二进制签名 | **v0.5.2**：签名版 macOS dmg + CLI，浏览器下载后双击即用 |
| **C 依赖其他** | C0 自动更新 · C1 Windows 签名 · C2/C3 Windows · C4 远程访问设计 · C5/C6 移动端（PWA 优先）· C7 cargo-dist/Homebrew | A7 冻结；Windows 签名资格与费用；移动端方向；sidecar-host 线落地情况 | Windows L（2–3 周）；移动端 L+ | 高：Windows 范围、远程访问的安全性 | **v0.6** Windows；移动端另立里程碑 |

## 工作顺序（Sonnet 同时最多 3 个）

```
第 1 批   A1 CI 加 macOS   ∥   A3 CLI 发布流水线   ∥   A5 daemon 复用
          Opus 同时做：A7 Windows 设计（摸底 check 并入第 2 批的 Sonnet 名额）
第 2 批   A4 Sin90/Cos72 多平台包（依赖 A3 定下的命名）   ∥   A6 桌面端 Linux 包   ∥   A7 摸底
第 3 批   A8 v0.5.1 清单 → 打 tag 发布 → 三处干净机器验收
—— Apple 账号到位 ——
第 4 批   B1（jason 配置 Secrets）→ B2 dmg ∥ B3 CLI/模块 → B5 v0.5.2
—— A7 冻结 + C1 有结论 ——
第 5 批   C2 Windows 实现（分片）→ C3 Windows 发布 v0.6
—— jason 确定移动端方向 ——
第 6 批   C4 远程访问设计 → C5 PWA 设计 → C6 实现
```

## 用 `AGENT24_DATA_DIR` 跑隔离数据目录的实例（MAINT-03）

默认数据根是 `$HOME/.agent24`：`daemon.json`、`logs/`、`agent24.db`、`attach/`、tool workspace 都在它下面。
设置环境变量 `AGENT24_DATA_DIR`（非空的**绝对路径**）后，数据根就是这个目录本身（**不再拼 `.agent24`**）；
空值或相对路径会被忽略，回落到默认。不设置时行为与以前完全一致。daemon、CLI 和桌面端读的是同一口径
（`agent24_protocol::state_file::state_dir()` 与桌面端 `daemonStatePath()`），所以只要它们在同一个环境里启动，就会彼此找到。

> ⚠️ 覆盖目录必须是**专用目录**（新建或空目录）：daemon 启动时会对它执行 `create_dir_all` 并设为 `0700`，
> 然后往里写 `agent24.db`、`workspace/`、`os/`、`logs/`、`attach/` 等。不要指向 `$HOME`、`Documents` 这类已有目录。
> 另：相对路径或空值会被**静默**忽略并回落到 `~/.agent24`，写错不会报错。

典型场景：**预览包与开发环境共存**。开发构建（如 `ab/kernel` 线）可能已把 `~/.agent24/agent24.db` 迁移到更新的 schema，
main 基线的预览包再打开它会报 `migration N was previously applied but is missing`。让预览包用自己的目录即可互不破坏：

```bash
# macOS 预览包：从终端直接启动可执行文件，环境变量才会传进去（Finder/Dock 启动不会带）
AGENT24_DATA_DIR="$HOME/.agent24-preview" /Applications/Agent24.app/Contents/MacOS/Agent24

# 或者只跑 daemon / CLI
AGENT24_DATA_DIR=/tmp/a24-x agent24d serve --auth-mode legacy-single-token   # 旧令牌、只供测试；不写默认是登记口服务模式
AGENT24_DATA_DIR=/tmp/a24-x agent24 daemon status
```

影响与注意：

- 隔离实例**看不到原数据**：会话、记忆、已装模块、`attach` 注册都在新目录里从零开始；原 `~/.agent24` 不会被迁移、复制或删除。
- 还有少数调用点没有跟随这个开关，会继续读写原 `~/.agent24`（因此覆盖目录**不是**完整隔离）：
  桌面端的 Open Design 组件（`apps/desktop/src/main/open-design-component.ts`，`~/.agent24/components`）。
  微信开发工具的 `daemon.json` 与 token 已通过共享 data-dir 跟随覆盖目录；旧 `nostr-bridge` 已移除，见 ADR-044 X7。
- 两个数据目录各有自己的 daemon 单例锁和 `daemon.json`，可以同时运行（端口由各自 daemon 决定）；
  但 CLI / 桌面端只会连上与自己 `AGENT24_DATA_DIR` 相同的那个 daemon。
- 想回到原数据，去掉这个变量重新启动即可；不需要也不应手动搬动 `agent24.db`。

## 24/7 服务（LaunchAgent）

M5 B1（#1710）起，`agent24 service install` 把守护进程装成**服务模式**：

- **运行方式**：plist 运行的是 `agent24d serve --port 0 --auth-mode capabilities --enroll-endpoint`。
  - `daemon.json` 里没有 token，ready 行和日志里也没有。
  - 客户端经数据目录下的 `enroll.sock` 登记。
  - 不再有 legacy 方式的服务。
- **复制件**：launchd 跑的不是 app 包里的那个 `agent24d`，而是它的一份复制件 `<数据目录>/bin/agent24d`，默认是 `~/.agent24/bin/agent24d`。
  - 这样 app 移动或升级时，正在跑的守护进程脚下的文件不会变。
  - install 先停掉旧服务，再替换复制件，再启动新的。
  - 复制件是按字节写的，不带源文件的扩展属性，包括 quarantine。
- **升级 app 后**：要再执行一次 `agent24 service install`，复制件才会换成新版本。它是幂等的：重写 plist、替换复制件、收紧 logs 权限，并 `launchctl bootout` + `bootstrap` 重载。由桌面端在启动时自动做，归 M5 B5。
- **停止**：`daemon.json` 里的 pid 等于 launchd 为服务 job 跑的那个进程时，`agent24 daemon stop` 经 launchd 给这个 job 发 SIGTERM（`launchctl kill`）。守护进程正常退出，退出码是 0；plist 设了 `KeepAlive{SuccessfulExit:false}`，所以 launchd 不会再把它拉起来。pid 不一致时（例如桌面端自己起的 capabilities 守护进程，或另一个数据目录的守护进程），stop 不经 launchd，仍由起它的宿主来停。
- **卸载**：`agent24 service uninstall` 同时删掉 plist 和复制件。复制件的位置按当前的 `AGENT24_DATA_DIR` 推算，所以安装时设了这个变量，卸载时也要设同一个值。
- **重装**：install 先停掉旧服务，等 launchd 报告的那个进程退出后才替换复制件。它等的是这个进程，不是数据目录的锁，因为桌面端起的守护进程也可能持着锁。等不到就报错：服务已卸载，复制件保持原样，要重跑 install。复制件所在的 `bin/` 是 0700，如果它是一个符号链接，install 拒绝。
- **查看**：`agent24 service status` 显示守护进程的认证模式，以及它的登记端点。
- **日志权限**：`logs/` 是 0700，日志文件是 0600。

## 需要 jason 决定或动手的事

1. **Apple 开发者账号**：到位后导出 Developer ID Application 证书和 App Store Connect API key，填进仓库 Secrets（B1，只能由你来做）。
2. **v0.5.1 不发 macOS dmg**（评审后改的建议）：从 macOS 15 起，未签名的 dmg 不能再用「右键 → 打开」放行，得去系统设置里手动放行，甚至要执行 `xattr -cr`，体验太差。所以 dmg 等签名后在 v0.5.2 发；v0.5.1 的 macOS 用户先用 CLI。
3. **Windows 签名**：Azure Trusted Signing 的个人验证据说只开放给美国和加拿大，请你先核实能不能申请；不能的话就改买 OV/EV 证书（C1，要花钱）。
4. **移动端方向**：遥控端要做哪些功能，远程访问走 tailscale、自建 relay 还是 Nostr。定下来之后再启动 C4。

## 命令行工具

macOS 的 DMG 安装不会自动替换终端中已有的 `agent24`。将 Agent24 拖入 **Applications**，打开应用，进入 **Settings → Command line tool**，点击 **Install / Update `agent24` command**。

设置页显示登录 shell 的 PATH 上首先命中的 CLI 路径、版本，以及应用包内的 CLI 版本。应用启动时发现 CLI 缺失或过期，会在托盘和设置页提示；启动时不弹窗。点击托盘提示可打开设置页。

安装会在 `/usr/local/bin/agent24` 创建指向本应用 `Contents/Resources/backend/agent24` 的符号链接。没有写入权限时，macOS 会请求管理员授权；取消授权会保留原命令。已有实体文件或指向其他位置的链接时，应用先询问，再将旧命令改名为同目录的 `agent24.bak-<日期>-<唯一标识>`，然后创建链接。

在原位置升级 App 后，链接使用新包里的 CLI。移动或删除 App 会让链接失效，请重新安装命令。不要从挂载的 DMG 内安装命令。

安装后打开新终端验证：

```bash
command -v agent24
agent24 --version
```

如果仍然命中其他旧 CLI，运行 `type -a agent24`，将 `/usr/local/bin` 放到该目录之前。AgentEar 等外部程序也需要让自己的 PATH 优先命中 `/usr/local/bin`，然后重新启动程序。shell alias、function 和已运行程序缓存的环境不会由桌面端修改。

### 手工链接到桌面应用

先确认 `/Applications/Agent24.app/Contents/Resources/backend/agent24 --version` 的输出。若 `/usr/local/bin/agent24` 已存在，先改名备份，再创建链接：

```bash
sudo mkdir -p /usr/local/bin
# 仅在旧文件或旧链接存在时执行；替换日期后缀，避免覆盖已有备份。
sudo mv /usr/local/bin/agent24 /usr/local/bin/agent24.bak-2026-10-28
sudo ln -sf /Applications/Agent24.app/Contents/Resources/backend/agent24 /usr/local/bin/agent24
```

### 单独安装 CLI

从 [GitHub Releases](https://github.com/iDoris-ai/Agent24/releases) 下载与你的平台、架构匹配的 CLI `tar.gz`。macOS Apple Silicon 选择 `agent24-<版本>-macos-arm64.tar.gz`，Intel 选择 `agent24-<版本>-macos-x64.tar.gz`。对照发行页的 `SHA256SUMS` 校验后解压，将 `agent24` 和 `agent24d` 一起放到 PATH 中的同一个目录；替换旧文件前先备份。

独立安装的 CLI 需要随版本手工更新。希望 CLI 随桌面 App 升级时，使用设置页的安装入口或上述符号链接。
