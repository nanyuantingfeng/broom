# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- GitHub Actions CI (`.github/workflows/ci.yml`) and universal macOS Release workflow (`.github/workflows/release.yml`) with optional Apple Developer ID signing/notarization and automated publishing to `nanyuantingfeng/homebrew-tap`.
- Release packaging and Homebrew template scripts (`scripts/package-release.sh`, `scripts/render-homebrew.sh`, `packaging/homebrew/Casks/broom.rb.tmpl`, `packaging/homebrew/Formula/broom.rb.tmpl`).
- Open-source repository documentation: MIT `LICENSE`, `CONTRIBUTING.md`, `CONTRIBUTING.zh-CN.md`, `CODE_OF_CONDUCT.md`, `SECURITY.md`, `CHANGELOG.md`, and GitHub issue/PR templates.
- Live runtime language switching in **Settings → Language** that updates the engine, menus, menu bar, and open windows immediately without relaunching.

### Changed
- Reset workspace and macOS app bundle version to `0.0.1`.
- Moved app icon source to `assets/icon.png`, updated `scripts/bundle.sh`, removed the legacy `docs/` directory, and consolidated accurate documentation into `README.md` and `README.zh-CN.md`.
- Updated all repository links, badges, and issue/release references to `nanyuantingfeng/broom`.

## [0.0.1] - 2026-12-10

### Added
- **Native Rust + GPUI desktop app (`broom-app`)** built with `gpui-kit` 0.13:
  - Unified transparent draggable titlebar, collapsible sidebar, light/dark appearance toggle, and bilingual UI (English / 简体中文).
  - **Overview**, **Reclaim lists** (Projects, Media, Caches, Models, Larges, Apps, Data), **Privacy / Browsers**, **Whole Disk** treemap, **Timeline**, and **External Disks** views.
  - **System Scan** page for structured System Junk, App Junk, and Internet Junk cleanup through Broom's safety executor.
  - **Startup Items** page for inspecting, filtering, and toggling macOS Login Items, User LaunchAgents, Global LaunchAgents, and System LaunchDaemons.
  - In-window **Settings** page (`⌘,`), native `NSStatusItem` menu bar status and quick actions, and `--demo` / `--snapshot` modes.
- **Core engine (`disk-core`)**:
  - Parallel pure-Rust `getattrlistbulk` scanner with chunked arena tree, `BRMIDX04` index persistence, automatic compaction, and FSEvents live index patching.
  - APFS clone and hard-link single counting plus exact shared-reclaim accounting.
  - Non-negotiable safety guards (`guards.rs`), transactional browser SQLite erasure (`foreign_db.rs`), SQLite history/journal store (`broom.sqlite`), and self-update verification (`update.rs`).
- **Command-line tool (`broom`)**: `things`, `reclaim`, `hibernate`, `wake`, `apps`, `uninstall`, `journal`, `top`, `scan`, and `bench`, including `--json` output for scripts and coding agents.
- **Privileged uninstall helper (`broom-helper`)** and macOS `.app` bundling via `scripts/bundle.sh` and `Makefile`.
