# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.0.4] - 2026-12-16

### Added
- **Per-path Finder reveal in Category views (`category.rs`)**: Every listed app data directory (`~/Library/Caches/...`, `~/Library/Application Support/...`, `~/Library/Logs/...`, etc.) and leaf item path can now be individually clicked to reveal directly in Finder.

### Changed
- Removed duplicate right-side Finder icon on child rows whose path is identical to the parent card header (keeping the top header Finder button).

### Fixed
- Fixed macOS `SIGABRT` crash when clicking Finder reveal or external links while a background scan/recognition is running (`platform.rs`): moved `reveal_in_finder` and `open_url` out-of-process via background `/usr/bin/open`, preventing AppKit's `NSWorkspace::activateFileViewerSelectingURLs:` nested run loop from re-entrantly borrowing GPUI's `AppCell`.

## [0.0.3] - 2026-12-15

### Added
- **AI Agent Sessions organizer & cleanup (`disk-core::agent_sessions`, `AI Sessions` sidebar page, and `broom sessions` CLI)**:
  - Discovers local sessions and companion bloat across 11 AI coding agents: **Claude Code**, **Codex**, **Antigravity** (with read-only `conversation_summaries.db` title/workspace resolution), **OMP (`~/.omp`)**, **Pi**, **OpenCode**, **Cline**, **Roo Code**, **Cursor**, **Windsurf**, and **Zed**.
  - Multi-dimensional views (`By Agent`, `By Project`, `Orphans`, `Companion`), cross-agent project grouping with deleted-project orphan detection, and per-session **Slim uploads / tool logs** cleanup that preserves transcripts.
  - Hard whitelist protecting configs, credentials, tokens, skills, plugins, hooks, rules, and databases; automatic 30-minute active-session lock; Trash-recoverable cleanup.
  - Added `~/.omp/agent/sessions` to `disk-core::insights` project activity signals.
- **`broom sessions` CLI subcommand** with `--agent`, `--orphans`, `--companion`, `--days`, `-n`, and `--json`.

### Changed
- Aligned all **Reclaim** category tables (`Projects`, `Media`, `Caches`, `Models`, `Larges`, `Apps`, `Data`, and `Browsers`) to the crisp **System Scan** Glass-in-Glass flush table layout.
- Unified concentric corner-radius tokens across all views (`10px` cards → `8px` recessed wells/toolbars → `7px` tiles/sidebar → `6px` chips → `12px` modals).
- Defaulted all collapsible list views (`Category`, `AI Sessions`, `Startup Items`, `System Scan`, `External Disks`) to collapsed on open.
- Stripped terminal Nerd Font PUA icon glyphs from extracted session titles for crisp desktop rendering.

### Fixed
- Fixed **Clean Up** confirmation sheet (`clean_sheet.rs`) clearing `clean_custom_items` before `AppModel::clean()` executed, restoring cleanup execution for **AI Sessions** and **System Scan**.
- Allowed **AI Sessions** cleanup while the background whole-disk scan is still running.

## [0.0.2] - 2026-12-13

### Added
- **macOS Liquid Glass UI redesign** using pure GPUI `WindowBackgroundAppearance::Blurred` with a transparent `gpui_base::Root` surface, Glass-in-Glass cards (`card_surface` + `recessed_well`), macOS native SF Pro tabular numerals (`tnum`), native segmented controls, and automatic Reduce Transparency fallback.
- **Live Window Opacity slider** (`5%–100%`, default `88%`) in **Settings → General** with a perceptual curve (`t^1.35`), instant whole-window preview, reset action, and `NSUserDefaults` persistence.
- **macOS Menu Bar template icon** (`assets/tray-icon.png`) replacing the free-space text readout in the menu bar while keeping free space and quick actions inside the dropdown menu.

### Changed
- Default main window width now opens at the resizable minimum width (`960×790`).
- Nothing is preselected automatically on initial scan or demo launch; users explicitly pick items or click **Safe Only** in category toolbars.
- Separated the titlebar **Rescan** button into its own standalone glass pill to the left of the Appearance / Settings capsule.

### Fixed
- Registered `cmd-q` keybinding and global `App::on_action` handlers (`Quit`, `Rescan`, `OpenSettings`, `CheckForUpdates`, `DismissOverlay`) so `⌘Q` and shortcuts work reliably regardless of focus state.
- Fixed subtitle text wrapping next to the **Clean Up** button in **Overview** at minimum window width (`960px`).
- Fixed macOS 15 `hdiutil: create failed - Resource busy` race during DMG release packaging (`scripts/package-release.sh`).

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
