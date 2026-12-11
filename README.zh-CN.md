<p align="center">
  <img src="assets/icon.png" width="128" height="128" alt="Broom 图标">
</p>

<h1 align="center">Broom</h1>

<p align="center">
  一款又快又实在的 macOS 磁盘空间与系统维护工具，基于 Rust 与 GPUI 构建。<br>
  它认得出项目、渲染帧、缓存、本地模型、应用、系统垃圾与开机启动项，告诉你哪些可以放心清。
</p>

<p align="center">
  <a href="README.md">English</a> · <b>简体中文</b>
</p>

<p align="center">
  <a href="https://github.com/nanyuantingfeng/broom/releases/latest"><img alt="最新版本" src="https://img.shields.io/github/v/release/nanyuantingfeng/broom"></a>
  <img alt="macOS 13+" src="https://img.shields.io/badge/macOS-13%2B%20(Apple%20Silicon%20%7C%20Intel)-blue">
  <img alt="Rust & GPUI" src="https://img.shields.io/badge/Rust-GPUI-orange">
  <a href="LICENSE"><img alt="许可证" src="https://img.shields.io/github/license/nanyuantingfeng/broom"></a>
</p>

---

做软件开发或折腾 AI 的人，磁盘满得特别快：每个实验都带一份 `node_modules` 和 `.venv`，
Rust 有 `target`，渲染视频留下成千上万张中间帧，还有 uv、npm、Homebrew 缓存、
Ollama / Hugging Face 模型，以及越积越多的系统与应用缓存。普通按文件夹统计大小的工具只能告诉你空间在*哪儿*；
Broom 告诉你那*是什么*、能不能重新生成、删了实际能腾出多少、以后怎么找回来。

## 亮点

- **原生 Rust + GPUI 桌面应用。** 纯 Rust `getattrlistbulk` 并行扫描引擎搭配 GPU 加速的
  `gpui-kit` 桌面界面，内存占用低，提供一体化透明可拖拽标题栏、可折叠侧边栏、深浅外观快捷切换、
  窗口内设置页（`⌘,`）与原生菜单栏状态面板。
- **认「东西」，不只认文件夹。** 项目、媒体（渲染帧）、缓存、模型、大文件、应用、数据、浏览器、
  全盘方块图、时间线、外接磁盘，各有清晰视图。
- **系统扫描与开机启动项管理。** 结构化扫描系统垃圾、应用垃圾和上网垃圾；内置 macOS 开机启动项管理，
  统一查看并开关登录项、用户/全局 LaunchAgents 与系统 LaunchDaemons。
- **知道你上次什么时候碰过它。** 活跃度综合来自 Claude Code、Codex、shell 历史（fish/zsh）与 Spotlight，
  不只看文件修改日期；30 天没动的项目算作沉睡。
- **账算清楚。** APFS 克隆和硬链接只算一次。如果某个 `.venv` 是从 uv 缓存克隆出来的，
  单删它腾不出空间，Broom 会直说，不许给你拿不到的空间。
- **默认就安全。** 能重新生成的东西直接删除，恢复命令记进日志；你自己的文件移到废纸篓。
  系统禁区、iCloud 云盘、照片资料库、`.git`、git 跟踪的文件、符号链接以及正在运行的程序占用项一概不碰；
  最近 7 天还在改的东西默认不勾。
- **实时索引。** 首次扫描后，分块 arena 索引（`BRMIDX04` 快照）通过 FSEvents 持续跟随磁盘变更，
  重新打开 App 通常不到一秒即可追上离线改动。
- **卸载应用，或者只清缓存。** 列出每个已安装应用及其 `~/Library` 数据：可将应用连同数据一起移到废纸篓，
  或保留应用仅清可重建缓存；签名正式版支持可选的特权卸载助手，卸载系统应用无需反复输入管理员密码。
- **外接磁盘也管。** 每块接入的本地可写外接磁盘都有独立页面，包含项目与渲染帧识别、方块图和独立清理。
- **App 与命令行共用引擎。** `broom` 命令行共享同一引擎、索引与 SQLite 日志，支持干净的 JSON 输出，
  便于脚本和编程 Agent 调用。
- **纯本地隐私与即时中英切换。** 磁盘信息绝不离开本机，无账号、无遥测；唯一可选网络请求是向 GitHub Releases
  检查更新（本地自编译版本默认关闭）。在**设置 → 语言**中切换简体中文 / English 立即生效，无需重启。

## 功能覆盖

### 空间清理与隐私

| 分区 | 例子 | 清理时会怎样 |
| --- | --- | --- |
| **项目** | `node_modules`、`.venv`、`target`、`.build`、`.next`、`.gradle`、`.dart_tool`、被 git 忽略的 `build`/`dist`/`out`、Python 缓存 | 直接删除，源码和 `.git` 不动；恢复命令（`pnpm install`、`uv sync`、`cargo build`…）记进日志。 |
| **媒体** | 渲染中间帧文件夹（`00001.png`…，≥ 300 张图片且 ≥ 50 MB） | 附近找到匹配帧数的成片才直接删除，否则移到废纸篓。 |
| **缓存** | uv、npm、npx、pnpm、bun、Yarn、pip、Homebrew、Cargo、Puppeteer、Xcode DerivedData、iOS 模拟器、Docker / OrbStack 构建缓存 | 工具有自带清理命令时优先运行（`uv cache prune`、`brew cleanup`…），否则直接删缓存目录。 |
| **模型** | Ollama、Hugging Face、ModelScope、LM Studio | 运行 `ollama rm`、`hf cache rm`、直接删除或移到废纸篓；默认不勾。 |
| **大文件** | 安装包（≥ 20 MB）、磁盘映像、虚拟机、视频、音频、压缩包、分片模型权重、「应用程序」以外的应用（≥ 100 MB） | 移到废纸篓；默认不勾，且排除 git 跟踪的文件。 |
| **应用** | `/Applications` 与 `~/Applications` 下的应用及其 `~/Library` 数据 | **卸载**：应用与数据一起移到废纸篓。**缓存**：仅删缓存、日志和窗口状态，保留应用和个人数据。应用运行时跳过。 |
| **数据** | 微信、Chrome、飞书、Notion、Claude 虚拟机、OrbStack、iPhone 备份（≥ 1 GB） | 从不直接删除，仅提供在对应应用内部清理的指引。 |
| **浏览器（隐私）** | Chrome、Edge、Brave、Arc、Vivaldi、Opera、Firefox、Zen、LibreWolf 等浏览器的历史记录、下载记录、Cookie、表单填充、上次标签页与缓存；Safari 缓存 | 数据库记录在独占事务中擦除（`PRAGMA secure_delete = ON` + `VACUUM`），缓存直接删除；永不预选，浏览器打开时跳过。Safari 历史记录仅给指引。 |

### 系统工具与空间透视

| 分区 | 说明 |
| --- | --- |
| **系统扫描** | 结构化扫描三大类别：**系统垃圾**（系统缓存、诊断与系统日志、已失效的用户启动项、iOS 照片/更新缓存、iOS 设备备份、废纸篓、下载目录）、**应用垃圾**（Xcode、微信、终端、Electron 及其他应用缓存与运行日志、闲置 `.dmg`/`.pkg` 安装包）与**上网垃圾**（邮件缓存——绝不碰 `~/Library/Mail`、Safari 与各浏览器缓存、macOS 下载隔离日志）。支持三态勾选、「仅选推荐 / 全选 / 清空选择」，统一走安全执行器与清理日志。 |
| **开机启动项** | 按所属应用分组展示 macOS **登录项**（通过 System Events）、**用户代理**（`~/Library/LaunchAgents`）、**全局代理**（`/Library/LaunchAgents`）与**系统守护进程**（`/Library/LaunchDaemons`）。读取真实的 `launchctl` 禁用状态，标出已失效可执行文件，支持在访达中定位精确的 `.plist`/`.app`，并在不删除配置文件的前提下直接开关（全局代理与系统守护进程会请求管理员授权）。 |
| **全盘** | 采用 16 色马赛克配色的交互式全盘方块图，支持目录钻取、文件预览、「在访达中显示」以及将已识别条目「加入清理…」。 |
| **时间线** | 基于 `broom.sqlite` 按天记录各类空间占用的堆叠柱状图、可用空间折线与每日明细增减变化。 |
| **外接磁盘** | 为接入的本地可写外接磁盘提供独立的项目/渲染帧识别、方块图与按卷清理。 |

## 系统要求

- **macOS 13 (Ventura) 及以上**（Apple 芯片或 Intel 均可）。
- 建议开启**完全磁盘访问**（系统设置 → 隐私与安全性 → 完全磁盘访问权限 → 加入 Broom；使用 `broom` 命令行时给对应终端开启）。未开启时，桌面、文稿、下载、iCloud 云盘、`~/Library/Containers`、`~/Library/Group Containers` 与 `/Volumes` 会被静默跳过，不会反复弹系统授权框。
- 从源码构建需要 [Rust](https://rustup.rs/) 工具链（Rust 2024 edition / Cargo）和 macOS Xcode Command Line Tools（`xcode-select --install`）。

## 快速上手

### 通过 Homebrew 安装

```sh
# 安装桌面应用 + 内置 broom 命令行（推荐）
brew install --cask nanyuantingfeng/tap/broom

# 或仅安装独立命令行工具
brew install --formula nanyuantingfeng/tap/broom
```

如需通过 Homebrew 彻底卸载：

```sh
brew uninstall --cask --zap nanyuantingfeng/tap/broom
```

也可以直接从 [GitHub Releases](https://github.com/nanyuantingfeng/broom/releases/latest) 下载 `Broom-<version>.dmg` 或 `broom-<version>-macos.zip`。

### 本地体验或源码构建

1. **先用演示模式安全体验**（完全不读写磁盘）：

   ```sh
   make demo                     # cargo run -p broom-app -- --demo
   ```

2. **构建并打开桌面应用**：

   ```sh
   make app                      # 输出到 build/Broom.app
   open build/Broom.app
   ```

3. **开启完全磁盘访问**（可选，推荐）：点概览页提示横幅里的「打开系统设置」，勾选 Broom 后重新打开即可。
4. **查看与清理：**
   - **概览**展示可用空间、分类容量条与保守计算的「还能放心腾出」（仅包含可再生项与工具自带缓存清理）；点「一键清理」可按操作类型逐项核对后确认。
   - 在侧边栏查看**项目**、**媒体**、**缓存**、**模型**、**大文件**、**应用**、**系统扫描**、**开机启动项**与**浏览器**。
   - 顶部标题栏支持折叠侧边栏、切换浅色/深色外观、重新扫描（`⌘R` 或 **Broom → 重新扫描**）及打开窗口内**设置**（`⌘,`）。
   - 点击 macOS 菜单栏中的可用空间数字，可查看扫描状态、前 3 项最大可清理项、打开主窗口或退出应用。

## 命令行（`broom`）

`broom` 与桌面应用共享同一引擎、FSEvents 索引和 SQLite 日志。运行打包后的 `Broom.app` 时，可在**设置 → 命令行**中点击「安装 broom / 移除链接」，将 `/usr/local/bin/broom` 链接到应用内置的 `Broom.app/Contents/Helpers/broom`。

```sh
broom things [--rescan] [-v] [--json] [--days 30]   # 查看空间占用与可清理项（只读）
broom things /Volumes/<disk>                        # 外接磁盘上的项目与渲染帧
broom reclaim [--select 1,2] [--add 3,5] [--remove 2] [--yes]   # 默认仅预演，加 --yes 真正执行
broom reclaim /Volumes/<disk> [--yes]               # 清理外接磁盘上的预选项
broom hibernate <project> [--yes]                   # 清理指定项目全部可再生构建产物
broom wake <project>                                # 打印休眠项目的恢复命令
broom apps [--json]                                 # 列出已安装应用及其 ~/Library 数据
broom uninstall <app> [--keep-app] [--yes]          # 卸载应用（加 --keep-app 仅清缓存）
broom journal                                       # 查看最近 50 条清理记录与恢复说明
broom top [path] [-n 25]                            # 直接从索引查看目录下最大条目
broom scan [paths…] [--threads N]                   # 全盘扫描并保存索引，或单次扫描指定路径
broom bench [path]                                  # 按线程数测试扫描器吞吐
```

### 环境变量与脚本集成

| 变量 | 作用 |
| --- | --- |
| `BROOM_LANG` | `zh` 或 `en`，强制指定命令行输出语言（兼容旧变量 `SMD_LANG`）。 |
| `BROOM_HOME` | 指定数据存放目录（默认：`~/Library/Application Support/Broom`）。 |

`broom things --json` 将进度输出到 `stderr`，`stdout` 输出干净 JSON，覆盖全部 9 种 `ThingKind`（`project`、`media`、`devCache`、`model`、`app`、`appData`、`system`、`largeFile`、`browser`）。适合脚本与编程 Agent 先读 JSON、再用不带 `--yes` 的 `broom reclaim --select …` 预演，待确认后再执行。

## 安全与隐私

`crates/disk-core/src/guards.rs` 中的硬性安全守卫对桌面端与命令行一视同仁，任何识别器都无法绕过：

- **永不删除或移入废纸篓：** `/`、`/Users`、个人文件夹本身、`~/Library` 本身、`/Volumes`、任意卷根目录、`/System`、`/usr`、`/bin`、`/sbin`、`/Library`、`/Applications/Utilities`、`/Applications` 与 `~/Applications` 本身、`~/Library` 下各核心顶层目录本身、iCloud 云盘（`~/Library/Mobile Documents`）、云存储目录（`~/Library/CloudStorage`）、`~/Library/Mail`、`~/Library/Messages`、`~/Library/Keychains`、`~/.ssh`、`~/.gnupg`、`.git` 目录内任意内容、照片/音乐/TV/iMovie/Final Cut 资料库，以及受 SIP（`SF_RESTRICTED`）保护的项目。
- **执行前逐项复查：** 动手前重新校验路径仍存在、不是符号链接、不含 git 跟踪文件（git 无法回答时按有跟踪拒绝）、未被任何运行中进程占用（无法列出进程时拒绝），且浏览器和应用必须先退出再清理/卸载。
- **保守默认策略：** 7 天内改动过的条目、个人文件、浏览器擦除、废纸篓与下载目录均不预选；支持官方清理命令的工具（uv、npm、pnpm、bun、Yarn、Homebrew、`simctl`、Docker）优先调用自身命令，从不运行 `docker system prune`。
- **完整日志与可恢复性：** 每次操作均记录到 `broom.sqlite`，保存实测释放字节与恢复命令（`broom journal`、`broom wake`）；删除 Python 虚拟环境前还会保存 `pyvenv.cfg` 与 `pip freeze`。
- **本地数据存储：** 数据统一存放在 `~/Library/Application Support/Broom/`（`index-<volume-uuid>.bin`、`last-report.json`、`report-<volume-uuid>.json`、`broom.sqlite`），下载的更新缓存位于 `~/Library/Caches/com.broom.Broom/Updates`，偏好设置位于 `com.broom.Broom`。

## 从源码构建与运行

Broom 是一个 Rust 2024 edition 的 Cargo workspace，包含 4 个 crate：

- `crates/disk-core` — 核心引擎：并行 `getattrlistbulk` 扫描器（`fastscan.rs`，`BRMIDX04`）、FSEvents 实时索引（`live_index.rs`）、APFS 共享块核算（`shared_accounting.rs`）、各类识别器（`recognizers/`）、系统扫描（`system_scan.rs`）、开机启动项（`startup.rs`）、硬安全守卫（`guards.rs`）、执行器（`reclaim.rs`）、SQLite 存储（`store.rs`）、自动更新（`update.rs`）与卸载助手协议（`privileged.rs`）。
- `crates/broom-app` — 基于 `gpui-kit` 0.13 的原生 macOS 桌面应用（二进制名 `broom-app`，窗口标题为 **Broom**）。
- `crates/broom` — 命令行工具（二进制名 `broom`，打包后内置于 `Broom.app/Contents/Helpers/broom`）。
- `crates/helper` — 特权卸载助手守护进程（`broom-helper`）与 `com.broom.Broom.helper.plist`。

> 说明：macOS 默认 APFS 卷不区分文件名大小写，`Broom` 与 `broom` 在 `target/` 下会冲突，因此桌面端二进制命名为 `broom-app`，命令行二进制为 `broom`。

```sh
git clone https://github.com/nanyuantingfeng/broom.git
cd broom

# 全工作区类型与静态检查
make check                                      # cargo check --workspace --all-targets
cargo clippy --workspace --all-targets

# 运行核心引擎单元与集成测试
make test                                       # cargo test -p disk-core

# 以 release 模式构建整个工作区
cargo build --release --workspace

# 构建 macOS 应用包（输出至 build/Broom.app）
make app                                        # ./scripts/bundle.sh --release
open build/Broom.app

# 打包 DMG、自动更新 ZIP、独立 CLI ZIP 与 SHA256SUMS（输出至 build/release/）
make release-pkg                                # ./scripts/package-release.sh

# 演示模式运行桌面界面（不读写真实磁盘）
make demo                                       # cargo run -p broom-app -- --demo

# 针对本机磁盘运行桌面界面
make run                                        # cargo run --release -p broom-app

# 运行命令行工具
cargo run --release -p broom -- --help
./target/release/broom things
```

## 自动发版与 Homebrew Tap

推送符合 `v*` 格式的版本标签（例如 `git tag -a v0.0.1 -m "Broom v0.0.1" && git push origin v0.0.1`）后，`.github/workflows/release.yml` 会自动执行：

1. 校验标签与 `Cargo.toml`、`crates/broom-app/Info.plist` 版本一致，并运行 Clippy 与 `disk-core` 测试。
2. 在 `macos-15`（`aarch64-apple-darwin`）与 `macos-15-intel`（`x86_64-apple-darwin`）上并行构建 Release 二进制，并通过 `lipo` 合并为 macOS 通用二进制。
3. 组装并签名（配置了 Apple 凭据时自动执行 Developer ID 签名与公证，否则自动降级为 ad-hoc 签名），打包发布 `Broom-<version>.dmg`、`Broom-<version>.zip`、`broom-<version>-macos.zip` 与 `SHA256SUMS` 到 GitHub Releases。
4. 基于 `packaging/homebrew/` 模板渲染 `Casks/broom.rb` 与 `Formula/broom.rb`，正式版自动推送更新到 [nanyuantingfeng/homebrew-tap](https://github.com/nanyuantingfeng/homebrew-tap)。

| Secret | 是否必需 | 用途 |
| --- | --- | --- |
| `HOMEBREW_TAP_TOKEN` | 自动推送 Homebrew 时必需 | 拥有 `nanyuantingfeng/homebrew-tap` `contents: write` 权限的 PAT |
| `APPLE_CERTIFICATE_P12_BASE64`、`APPLE_CERTIFICATE_PASSWORD`、`APPLE_SIGN_IDENTITY` | 可选（Developer ID 签名） | Base64 编码的 `.p12` 证书、证书密码与签名身份名称 |
| `APPLE_NOTARY_KEY_BASE64`、`APPLE_NOTARY_KEY_ID`、`APPLE_NOTARY_ISSUER_ID` | 可选（Apple 公证） | Base64 编码的 App Store Connect API `.p8` 密钥、Key ID 与 Issuer ID |
| `APPLE_TEAM_ID` | 可选 | 编译期固定自动更新校验的 `BROOM_TEAM_ID`（不配置时自动读取应用自身签名团队 ID） |

## 参与贡献与社区规范

- [贡献指南](CONTRIBUTING.zh-CN.md)（[English](CONTRIBUTING.md)）
- [行为准则](CODE_OF_CONDUCT.md)
- [安全策略](SECURITY.md)
- [更新日志](CHANGELOG.md)

## 致谢

- 最初灵感源自 [suck-my-disk](https://github.com/kadaliao/suck-my-disk)。
- 桌面端界面基于 [gpui-kit](https://crates.io/crates/gpui-kit) 构建。

## 许可证

MIT 许可证，见 [LICENSE](LICENSE)。
