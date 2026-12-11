# 参与 Broom 贡献

[English](CONTRIBUTING.md) · **简体中文**

感谢你对 Broom 的兴趣！Broom 会扫描并清理用户 Mac 上的文件，因此每一笔改动都把**安全、准确、清晰**放在首位。

## 参与方式

- **反馈问题**（特别是误报、意外触发 macOS 隐私弹窗或空间估算不准），请提交 [GitHub Issue](https://github.com/nanyuantingfeng/broom/issues)。
- **提议或实现新识别器**，支持更多开发缓存、构建产物或本地模型目录。
- **完善文档与翻译**（所有用户可见文案和核心文档均维护英文与简体中文双语版本）。
- **提交代码修复或功能增强**（Pull Request）。

参与社区交流前请阅读[行为准则](CODE_OF_CONDUCT.md)。如果发现安全漏洞，请勿公开提交 Issue，而是按照[安全策略](SECURITY.md)私下报告。

## 本地开发环境

### 前置条件

- macOS 13 (Ventura) 及以上（Apple 芯片或 Intel）
- 支持 Rust 2024 edition 的 [Rust](https://rustup.rs/) 工具链（含 `cargo`、`clippy`、`rustfmt`）
- macOS Xcode Command Line Tools（`xcode-select --install`）

### 常用命令

```sh
# 检查工作区所有 crate 与目标
make check                      # cargo check --workspace --all-targets

# 运行 Clippy 静态检查
cargo clippy --workspace --all-targets

# 运行核心引擎单元与集成测试
make test                       # cargo test -p disk-core

# 在演示模式下运行桌面界面（完全不读写磁盘）
make demo                       # cargo run -p broom-app -- --demo

# 以 release 模式针对本机磁盘运行桌面界面
make run                        # cargo run --release -p broom-app

# 构建 macOS 应用包（build/Broom.app）
make app                        # ./scripts/bundle.sh --release
```

修改扫描器、实时索引、识别器、执行器或 GPUI 界面前，请先阅读 [README.zh-CN.md](README.zh-CN.md#从源码构建与运行) 中的工作区结构说明。

## 编码规范

- **工作区 Lint 约束**：`Cargo.toml` 启用了 `clippy::todo = "deny"`、`clippy::dbg_macro = "deny"` 与 `clippy::unwrap_used = "deny"`，请显式处理错误，避免使用 `.unwrap()`。
- **安全边界不可绕过**：
  - 绝不绕过或削弱 `crates/disk-core/src/guards.rs` 中的安全守卫。
  - 预选必须保持保守：只有可安全重建或由工具自身命令清理（且满足 7 天静默期等条件）的条目才可预选；绝不预选用户文件（`Tier::Yours`）、浏览器记录擦除（`Tier::Erase`）、废纸篓或下载目录。
  - 未获得完全磁盘访问权限时绝不触发 macOS 隐私弹窗，统一遵守 `privacy::roots_to_skip()`。
- **中英双语文案**：所有用户可见文本统一通过 `disk_core::fmt::l("中文", "English")` 输出。
- **索引快照兼容性**：修改 `crates/disk-core/src/fastscan.rs` 中的节点结构或二进制格式时，必须递增 `MAGIC`（当前为 `b"BRMIDX04"`），确保旧快照被安全拒绝并重建。
- **代码格式化**：提交前请运行 `cargo fmt --all`。

## 新增识别器指南

在 `crates/disk-core/src/recognizers/` 中新增识别器时，请遵循：

1. 确认工具的数据存储方式，以及是否有官方自带的清理命令。
2. 优先复用内存中的 `ScanTree` 节点和标记位，避免额外的磁盘遍历。
3. 为每个可再生条目提供准确的 `restore` 恢复命令或说明，并在条目活跃、无锁文件或存在共享块时给出清晰警告。
4. 在 `crates/disk-core/src/` 或 `crates/disk-core/tests/recognizers.rs` 中补充测试。
5. 同步更新 `README.md` 与 `README.zh-CN.md`。

## 提交 Pull Request 流程

1. Fork 仓库并从 `main` 拉出语义清晰的功能或修复分支。
2. 每个 PR 尽量聚焦单一问题或功能。
3. 提交前确保通过 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets` 与 `cargo test -p disk-core`。
4. 按 PR 模板说明变更内容、安全评估及文档更新。
5. 对用户可见的变更，请在 `CHANGELOG.md` 的 `[Unreleased]` 下补充条目。
