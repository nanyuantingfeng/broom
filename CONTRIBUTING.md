# Contributing to Broom

**English** · [简体中文](CONTRIBUTING.zh-CN.md)

Thank you for your interest in contributing to Broom! Because Broom inspects
and deletes files on users' Macs, every change prioritizes **safety, accuracy,
and clarity**.

## Ways to Contribute

- **Report bugs** (especially false positives, unexpected macOS privacy prompts,
  or inaccurate size estimates) via [GitHub Issues](https://github.com/nanyuantingfeng/broom/issues).
- **Request or implement recognizers** for additional developer caches, build
  artifacts, or model stores.
- **Improve documentation and translations** (all user-facing text and primary
  docs are maintained in English and 简体中文).
- **Submit fixes or enhancements** via pull requests.

Please review our [Code of Conduct](CODE_OF_CONDUCT.md) before participating.
For security vulnerabilities, see [SECURITY.md](SECURITY.md) instead of opening
a public issue.

## Development Setup

### Prerequisites

- macOS 13 (Ventura) or later (Apple silicon or Intel)
- [Rust](https://rustup.rs/) toolchain supporting Rust 2024 edition (`cargo`, `clippy`, `rustfmt`)
- macOS Xcode Command Line Tools (`xcode-select --install`)

### Common Commands

```sh
# Check all crates and targets
make check                      # cargo check --workspace --all-targets

# Run clippy with workspace lints
cargo clippy --workspace --all-targets

# Run core engine unit and integration tests
make test                       # cargo test -p disk-core

# Launch desktop UI safely in demo mode (reads/writes nothing on disk)
make demo                       # cargo run -p broom-app -- --demo

# Launch desktop UI in release mode against your local disk
make run                        # cargo run --release -p broom-app

# Build macOS application bundle (build/Broom.app)
make app                        # ./scripts/bundle.sh --release
```

See the [Build and run from source](README.md#build-and-run-from-source) section
for the workspace layout before modifying the scanner, live index, recognizers,
executor, or GPUI views.

## Coding Standards

- **Workspace lints**: `Cargo.toml` sets `clippy::todo = "deny"`,
  `clippy::dbg_macro = "deny"`, and `clippy::unwrap_used = "deny"`. Handle
  errors explicitly instead of calling `.unwrap()`.
- **Safety is non-negotiable**:
  - Never bypass or weaken `crates/disk-core/src/guards.rs`.
  - Keep preselection conservative: only items that are safely rebuildable or
    cleaned by their own tool (and quiet for 7+ days where applicable) may be
    preselected. Never preselect user files (`Tier::Yours`), browser erasure
    (`Tier::Erase`), Trash, or Downloads.
  - Never trigger macOS privacy prompts when Full Disk Access is absent; respect
    `privacy::roots_to_skip()`.
- **Bilingual UI & CLI**: Route every user-facing string through
  `disk_core::fmt::l("中文", "English")`.
- **Index binary compatibility**: If you modify the node layout or binary
  snapshot format in `crates/disk-core/src/fastscan.rs`, bump `MAGIC` (currently
  `b"BRMIDX04"`) so existing snapshots rebuild cleanly.
- **Formatting**: Run `cargo fmt --all` before committing.

## Adding a Recognizer

When proposing or implementing a new recognizer in
`crates/disk-core/src/recognizers/`:

1. Verify how the tool stores its files and whether it has its own official
   cleanup command.
2. Prefer in-memory `ScanTree` nodes and marker bits over extra filesystem walks.
3. Provide an accurate `restore` command or instructions for every rebuildable
   item, and clear warnings when an item is active, unverified, or shared.
4. Add tests in `crates/disk-core/src/` or `crates/disk-core/tests/recognizers.rs`.
5. Update `README.md` and `README.zh-CN.md` to document the new recognizer.

## Pull Request Process

1. Fork the repository and create a descriptive branch from `main`.
2. Keep pull requests focused on a single bug fix or feature.
3. Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets`,
   and `cargo test -p disk-core`.
4. Fill out the pull request template, including any safety implications and
   documentation updates.
5. Update `CHANGELOG.md` under `[Unreleased]` for user-visible changes.
