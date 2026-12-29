# 在 Linux 上从源码构建 Agent24

> 2026-12-29 起，Agent24 的发布**不再包含 Linux 预编译产物**（命令行包、桌面 AppImage / deb、Open Design 的 Linux 组件包）。
> v0.7.15 及以前的发布按当时的工作流带有 Linux 产物；**0.7.15 之后的版本**只发 macOS（以及另行发布的平台），Linux 用户按本文自己构建。
> CI 仍在 Linux（GitHub 的 `ubuntu-latest`）上编译并测试 Rust 内核与前端，这是本文成立的依据。

本文每条命令都注明依据（CI 作业、`package.json` 脚本或 Cargo 工作区）。作者在 macOS 上整理本文，**Linux 上的步骤没有在本机验证**，标注「依据 CI 的 Linux 作业，未在本机验证」的，表示同样的命令在 CI 的 Linux 作业里跑过。

## 1. 前置依赖

| 依赖 | 版本 | 依据 |
|---|---|---|
| Rust 工具链 | stable（仓库**没有**固定版本：没有 `rust-toolchain.toml`）；工作区用 `edition = "2024"`，所以至少要支持 2024 edition 的 Rust | `.github/workflows/ci.yml` 的 `rust` 作业：`rustup toolchain install stable --profile minimal --component rustfmt,clippy`；`rust/Cargo.toml` 的 `edition` |
| Node.js | 22 及以上 | 根 `package.json` 的 `"engines": { "node": ">=22" }`；`ci.yml` 用 `node-version: '22'` |
| pnpm | 9.12.0 | 根 `package.json` 的 `"packageManager": "pnpm@9.12.0"` |
| 系统库 | CI 的 Linux 编译/测试作业**没有额外安装任何系统包**，用的是 GitHub `ubuntu-latest` 镜像自带的工具链。`agent24-comm` 的钥匙串依赖特意选了纯 Rust 的 D-Bus 客户端（zbus），不需要 libdbus 头文件 | `ci.yml` 的 `rust`、`typecheck-test` 作业里没有 `apt-get`；`rust/crates/agent24-comm/Cargo.toml` 中 keyring 依赖的注释 |

说明：在精简的系统上，Rust 链接需要系统的 C 编译器与链接器（`cc`）。这是 Rust 在 Linux 上的通用要求，不是从 CI 作业里抄来的命令；包名请按你的发行版自行确定。

安装 Rust stable（依据 `ci.yml`）：

```bash
rustup toolchain install stable --profile minimal
```

## 2. 构建内核与命令行

内核是 `agent24d`，命令行是 `agent24`（Cargo 包 `agent24-cli`）。在仓库根目录：

```bash
cd rust
cargo build --release --bin agent24 --bin agent24d
```

- 依据：`.github/workflows/release.yml` 的 `Build` 步骤；v0.7.15 及以前这一步在 `ubuntu-22.04` / `ubuntu-22.04-arm` 上跑过（`git show v0.7.15:.github/workflows/release.yml`）。未在本机验证。
- 产物：`rust/target/release/agent24`、`rust/target/release/agent24d`。
- 也可以用 `apps/desktop/package.json` 的脚本 `build:rust`（`cargo build --release -p agent24d -p agent24-cli --manifest-path ../../rust/Cargo.toml`），效果相同。

可选：自己跑一遍 CI 的测试（依据 `ci.yml` 的 `rust` 作业，未在本机验证）：

```bash
cd rust
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

CI 另外会下载并按 `locks/hyphae.lock.json` 校验 Hyphae 的 linux-x64 二进制，设 `HYPHAE_TEST_BIN` 后才跑与真实 Hyphae 相关的集成测试；自己构建时可以不管这一步。

## 3. 运行

`agent24` 找 `agent24d` 的顺序：环境变量 `AGENT24D_BIN` → 与 `agent24` 同目录的 `agent24d` → `PATH` 里的 `agent24d`（`rust/apps/agent24-cli/src/main.rs`）。所以把两个二进制放在同一个目录即可。

```bash
./target/release/agent24 daemon start
./target/release/agent24 daemon status
./target/release/agent24 daemon stop
```

依据：`README.md` 的「CLI 快速开始」；`release.yml` 的「daemon start / health / stop」自检（v0.7.15 及以前在 Linux 上跑过）。未在本机验证。

确认内核在跑（依据 `release.yml` 的同一自检）：

```bash
PORT="$(jq -r '.port' "$HOME/.agent24/daemon.json")"
curl -s "http://127.0.0.1:$PORT/api/v1/health"
```

数据目录默认 `~/.agent24`，可以用 `AGENT24_DATA_DIR` 指向一个专用的绝对路径（见 `docs/Deployment/README.md` 的 MAINT-03 一节）。

### 关于「安装为后台服务」

`agent24 service install|uninstall|status` **只实现了 macOS 的 LaunchAgent**（`rust/apps/agent24-cli/src/service.rs` 调用的是 `launchctl`），仓库里**没有** systemd 用户服务的实现。在 Linux 上不要用 `agent24 service install`；需要常驻时请手动 `agent24 daemon start`，或者自己写服务配置（仓库不提供，也没有验证过）。

## 4. 构建桌面程序（可选）

`apps/desktop/package.json` 里有 Linux 的打包配置（`build.linux`：目标 AppImage、deb）和脚本 `build:linux`。在仓库根目录：

```bash
pnpm install --frozen-lockfile
pnpm --filter @agent24/desktop build:linux
```

- `build:linux` = `pnpm build:rust && pnpm build && electron-builder --linux`（依据 `apps/desktop/package.json`）。
- 安装依赖时**不要**设 `ELECTRON_SKIP_BINARY_DOWNLOAD=1`：打包需要真实的 Electron 二进制（CI 的 `typecheck-test` 作业设了它，是因为那个作业不打包）。
- 产物在 `apps/desktop/release/`（`build.directories.output`）；deb 文件名为 `agent24-desktop_<版本>_<架构>.deb`（`build.deb.artifactName`）。
- v0.7.15 及以前的发布工作流在 `ubuntu-22.04` 上做过同样的打包：`git show v0.7.15:.github/workflows/release-desktop.yml`。那里装 deb 用的是 `sudo apt-get install -y ./agent24-desktop_<版本>_amd64.deb`，在无图形环境下试运行 AppImage 用的是 `xvfb-run -a <AppImage> --appimage-extract-and-run --no-sandbox`。**本文的步骤没有在 Linux 上验证过。**
- 自建的桌面包里只带 `agent24d` 和 `agent24` 两个二进制（`build.linux.extraResources`）。Sin90、Documents、iDoris 这些随包组件只在 macOS 的打包配置里（`build.mac.extraResources`），Linux 包里没有。

## 5. 各模块在 Linux 上的情况

以仓库里的锁文件和代码为准（2026-12-29 核对）：

| 模块 | 情况 | 依据 |
|---|---|---|
| 内核 `agent24d` / 命令行 `agent24` | 能构建，CI 在 Linux 上编译并测试 | `ci.yml` 的 `rust` 作业 |
| iDoris（模型网关）与 oMLX | iDoris 的锁只有 `darwin-arm64` 资产，Linux 上无法自动安装；oMLX 是 Apple Silicon 原生的运行时。因此 Linux 上没有随附的本地模型对话。开发调试可以用 `AGENT24_DEV_IDORIS_URL` / `AGENT24_DEV_IDORIS_KEY` 指向一个在别处运行的 iDoris（README「LLM 运行时」一节），**未在 Linux 上验证** | `locks/idoris.lock.json`；`README.md` |
| Hyphae（通信） | 锁里有 `linux-x64` 资产（没有 linux-arm64）；CI 在 Linux x64 上复现该二进制并跑真实 Hyphae 的集成测试。桌面/后台在 Linux 上实际收发消息**未验证** | `locks/hyphae.lock.json`；`.github/workflows/hyphae-lock-verify.yml`；`ci.yml` |
| Open Design（设计） | 裁决 J-A2：Linux 各版本显示「本平台暂不支持」。自建的桌面不带 Open Design 组件清单，Design 页会报组件不可用；发布页也不再有 Linux 的 Open Design 组件包 | `docs/architecture/COMPONENT-SPEC-v1.md` 甲.7；`apps/desktop/scripts/ensure-open-design-component-dir.mjs` |
| 方舟（Ark） | 锁只有 `darwin-arm64`、`darwin-x64` 资产，Linux 上不可用 | `locks/ark.lock.json` |
| Sin90、Documents | 只随 macOS 包附带，Linux 自建包里没有 | `apps/desktop/package.json` 的 `build.mac.extraResources` |
| 钥匙串 | 走 Secret Service（D-Bus）；没有会话总线时报「不可用」，不会编译失败。依赖的 zbus 4.4.0 有公告 RUSTSEC-2026-0724（只影响 Linux），已登记例外 | `rust/crates/agent24-comm/Cargo.toml`；`scripts/release-audit-exceptions.json` |

## 6. 升级

没有 Linux 的自动更新（桌面的应用内更新只认 macOS 的 dmg，见 `apps/desktop/src/main/app-update.ts`）。升级就是拉取新代码后重新构建：

```bash
git pull
cd rust && cargo build --release --bin agent24 --bin agent24d
```

桌面程序同样重新跑第 4 节的命令。重新构建前先 `agent24 daemon stop`，换好二进制后再 `agent24 daemon start`。

## 7. 已知限制

- 以上 Linux 步骤没有在本机验证；CI 只保证源码能在 Linux（x64）上编译并通过测试，不保证桌面程序在各发行版上能用。
- 没有 systemd 用户服务（见第 3 节）。
- 没有随附的本地模型（iDoris 只发 macOS Apple Silicon，见第 5 节）。
- Open Design、方舟、Sin90、Documents 在 Linux 上不可用或未随包。
- CI 的 Linux 作业只在 x64 上跑；arm64 的 Linux 只在 v0.7.15 及以前的发布工作流里编译过命令行包，现在没有任何 CI 覆盖。
