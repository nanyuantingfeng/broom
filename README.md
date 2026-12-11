<p align="center">
  <img src="assets/icon.png" width="128" height="128" alt="Broom icon">
</p>

<h1 align="center">Broom</h1>

<p align="center">
  A fast, honest disk-space and macOS maintenance tool, built in Rust and GPUI.<br>
  It recognizes projects, render frames, caches, local models, apps, system junk and startup items, and tells you what can safely go.
</p>

<p align="center">
  <b>English</b> · <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <a href="https://github.com/nanyuantingfeng/broom/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/nanyuantingfeng/broom"></a>
  <img alt="macOS 13+" src="https://img.shields.io/badge/macOS-13%2B%20(Apple%20Silicon%20%7C%20Intel)-blue">
  <img alt="Built with Rust & GPUI" src="https://img.shields.io/badge/Rust-GPUI-orange">
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/github/license/nanyuantingfeng/broom"></a>
</p>

---

Disks of people who build software and work with AI fill up fast: `node_modules`
and `.venv` in every experiment, Rust `target` folders, thousands of rendered
video frames, uv / npm / Homebrew caches, Ollama and Hugging Face models, and
accumulated system/app caches. A folder-size tool shows you *where* the bytes
are. Broom tells you *what* they are, whether they can be rebuilt, how much
deleting them really frees, and how to get them back.

## Highlights

- **Native Rust + GPUI desktop app.** Powered by a pure-Rust `getattrlistbulk`
  parallel scanner and GPU-accelerated `gpui-kit` interface with low memory
  overhead, unified transparent draggable titlebar, collapsible sidebar, quick
  light/dark toggle, in-window Settings (`⌘,`), and a native menu bar status item.
- **Recognizes things, not just folders.** Dedicated views for Projects, Media
  (render frames), Caches, Models, Larges, Apps, Data, Browsers, Whole Disk
  treemap, Timeline, and External Disks.
- **System Scan & Startup Items.** Structured cleanup for System Junk, App Junk,
  and Internet Junk, plus a macOS Startup & Login Items manager covering Login
  Items, User/Global LaunchAgents, and System LaunchDaemons.
- **Knows when you last worked on something.** Activity signals come from Claude
  Code, Codex, shell history (fish/zsh), and Spotlight — not just file timestamps.
  Projects untouched for 30 days count as asleep.
- **Honest numbers.** APFS clones and hard links are counted once. If a `.venv`
  is a clone of the uv cache, deleting it alone frees nothing, and Broom says so
  instead of promising space you won't get.
- **Safe by default.** Rebuildable items are deleted with a restore command
  logged in the journal; your own files go to the Trash. Protected system paths,
  iCloud Drive, Photos, `.git`, git-tracked files, symlinks, and anything a
  running program uses are never touched, and items changed in the last 7 days
  are never preselected.
- **Live index.** After the first scan, the chunked arena index follows the disk
  via FSEvents (`BRMIDX04` snapshot) and catches up on reopen in under a second.
- **Uninstall apps, or clear only their caches.** Every installed app is listed
  with its `~/Library` data. Move the app and its data to the Trash together, or
  keep the app and clear only rebuildable caches. An optional signed privileged
  helper lets system-owned apps uninstall without repeated Finder password prompts.
- **External disks.** Connected local writable disks get their own page with
  project/frame recognition, a treemap, and volume-scoped Clean Up.
- **App and command line.** `broom` shares the same engine, index, and SQLite
  journal as the desktop app, and outputs clean JSON for scripts and coding agents.
- **Local only & instant bilingual UI.** Nothing about your disk leaves your Mac:
  no telemetry, no account. The only optional network request is the GitHub
  Releases update check (disabled by default in local builds). Switch between
  English and 简体中文 in **Settings → Language** with immediate effect — no
  relaunch required.

## What it covers

### Reclaim & Privacy

| Section | Examples | What happens when you clean it |
| --- | --- | --- |
| **Projects** | `node_modules`, `.venv`, `target`, `.build`, `.next`, `.gradle`, `.dart_tool`, git-ignored `build`/`dist`/`out`, Python caches | Deleted; source and `.git` stay. A restore command (`pnpm install`, `uv sync`, `cargo build`…) is recorded in the journal. |
| **Media** | Rendered frame folders (`00001.png`…, ≥ 300 images & ≥ 50 MB) | Deleted only when a matching final video is found nearby; otherwise moved to the Trash. |
| **Caches** | uv, npm, npx, pnpm, bun, Yarn, pip, Homebrew, Cargo, Puppeteer, Xcode DerivedData, iOS Simulators, Docker / OrbStack build cache | Runs the tool's own cleanup command when available (`uv cache prune`, `brew cleanup`…), otherwise deletes the cache folder. |
| **Models** | Ollama, Hugging Face, ModelScope, LM Studio | `ollama rm`, `hf cache rm`, delete, or Trash. Nothing preselected. |
| **Larges** | Installers (≥ 20 MB), disk images, VMs, videos, audio, archives, sharded model weights, apps outside Applications (≥ 100 MB) | Moved to the Trash. Nothing preselected; git-tracked files are excluded. |
| **Apps** | Apps in `/Applications` and `~/Applications` with their `~/Library` data | **Uninstall**: app and data go to the Trash. **Caches**: caches, logs, and window state are deleted while the app and user data stay. Skipped while running. |
| **Data** | WeChat, Chrome, Lark, Notion, Claude VMs, OrbStack, iPhone backups (≥ 1 GB) | Never deleted; provides in-app cleanup instructions. |
| **Browsers (Privacy)** | History, download list, cookies, autofill forms, last session, and cache for Chrome, Edge, Brave, Arc, Vivaldi, Opera, Firefox, Zen, LibreWolf, etc.; Safari cache | Records erased transactionally (`PRAGMA secure_delete = ON` + `VACUUM`), caches deleted. Never preselected; skipped while the browser is open. Safari history is guidance only. |

### System Tools & Explore

| Section | What it does |
| --- | --- |
| **System Scan** | Structured scan across **System Junk** (system caches, diagnostic logs, broken user startup agents, iOS photo/update caches, iOS backups, Trash, Downloads), **App Junk** (Xcode, WeChat, terminals, Electron & other app caches/logs, unused `.dmg`/`.pkg` installers), and **Internet Junk** (Mail cache — never `~/Library/Mail`, Safari/browser caches, macOS download quarantine log). Uses tri-state selection, Safe Only / Select All / Clear, and Broom's guarded executor. |
| **Startup Items** | Lists and groups macOS **Login Items** (via System Events), **User LaunchAgents** (`~/Library/LaunchAgents`), **Global LaunchAgents** (`/Library/LaunchAgents`), and **System LaunchDaemons** (`/Library/LaunchDaemons`) by owning app. Shows live `launchctl` status pills, flags broken executables, reveals exact `.plist`/`.app` files in Finder, and toggles items on/off without deleting configuration files (prompts for administrator privileges for global agents and system daemons). |
| **Whole Disk** | Interactive squarified treemap with a 16-color mosaic palette, drill-down navigation, file preview, **Show in Finder**, and **Add to Clean Up…** for recognized items. |
| **Timeline** | Daily stacked category usage bars, free-space trend line, and per-day item growth/shrinkage diffs from `broom.sqlite`. |
| **External Disks** | Per-volume project & render-frame recognition, treemap, and volume-scoped Clean Up for connected local writable drives. |

## Requirements

- **macOS 13 (Ventura) or later** (Apple silicon or Intel).
- **Full Disk Access** is recommended for complete numbers (System Settings → Privacy & Security → Full Disk Access → add Broom, or your terminal app for `broom`). Without it, privacy-protected folders (`Desktop`, `Documents`, `Downloads`, `iCloud Drive`, `~/Library/Containers`, `~/Library/Group Containers`, and `/Volumes`) are skipped cleanly instead of triggering macOS prompts.
- Building from source requires the [Rust](https://rustup.rs/) toolchain (Rust 2024 edition / Cargo) and macOS Xcode Command Line Tools (`xcode-select --install`).

## Quick start

### Install via Homebrew

```sh
# Desktop app + bundled broom CLI (recommended)
brew install --cask nanyuantingfeng/tap/broom

# Or install the standalone CLI only
brew install --formula nanyuantingfeng/tap/broom
```

To uninstall completely with Homebrew:

```sh
brew uninstall --cask --zap nanyuantingfeng/tap/broom
```

Or download `Broom-<version>.dmg` / `broom-<version>-macos.zip` directly from [GitHub Releases](https://github.com/nanyuantingfeng/broom/releases/latest).

### Try or build locally

1. **Try demo mode safely** (no disk reads or writes):

   ```sh
   make demo                     # cargo run -p broom-app -- --demo
   ```

2. **Build and launch Broom** against your local disk:

   ```sh
   make app                      # builds build/Broom.app
   open build/Broom.app
   ```

3. **Grant Full Disk Access** (optional, recommended): click **Open System Settings** in the overview banner, enable Broom, and reopen the app.
4. **Review and clean:**
   - **Overview** shows free space, a capacity bar, and the conservative **You can safely free** total (rebuildable items and tool-managed caches only). Click **Clean Up** to review every action grouped by type before confirming.
   - Explore **Projects**, **Media**, **Caches**, **Models**, **Larges**, **Apps**, **System Scan**, **Startup Items**, and **Browsers** in the sidebar.
   - Use the titlebar for collapsing the sidebar, toggling Light/Dark mode, rescanning (`⌘R` or **Broom → Rescan**), and opening in-window **Settings** (`⌘,`).
   - Click the free-space number in the macOS menu bar to inspect scan status, top 3 largest reclaimable items, open the main window, or quit Broom.

## Command line (`broom`)

`broom` shares the engine, FSEvents index, and cleanup journal with the desktop app. When running `Broom.app`, you can link `/usr/local/bin/broom` to `Broom.app/Contents/Helpers/broom` from **Settings → Command Line** (**Install broom** / **Remove Link**).

```sh
broom things [--rescan] [-v] [--json] [--days 30]   # what uses space and what can go (read-only)
broom things /Volumes/<disk>                        # projects & render frames on an external disk
broom reclaim [--select 1,2] [--add 3,5] [--remove 2] [--yes]   # dry run unless --yes is passed
broom reclaim /Volumes/<disk> [--yes]               # reclaim preselection on an external disk
broom hibernate <project> [--yes]                   # delete a project's rebuildable artifacts
broom wake <project>                                # print restore commands for a hibernated project
broom apps [--json]                                 # installed apps and their ~/Library data
broom uninstall <app> [--keep-app] [--yes]          # uninstall an app (or clear only its caches)
broom journal                                       # last 50 cleanup actions & restore notes
broom top [path] [-n 25]                            # biggest entries under a path from the index
broom scan [paths…] [--threads N]                   # full disk scan (saves index) or one-off scan
broom bench [path]                                  # benchmark scanner throughput by thread count
```

### Environment variables & scripting

| Variable | Effect |
| --- | --- |
| `BROOM_LANG` | `zh` or `en` forces CLI output language (`SMD_LANG` also accepted as fallback). |
| `BROOM_HOME` | Override data directory (default: `~/Library/Application Support/Broom`). |

`broom things --json` writes progress to `stderr` and clean JSON to `stdout` with all 9 `ThingKind` values (`project`, `media`, `devCache`, `model`, `app`, `appData`, `system`, `largeFile`, `browser`). For scripts and coding agents: inspect `broom things --json`, preview with `broom reclaim --select …` (dry run), and pass `--yes` only after explicit confirmation.

## Safety & privacy

Safety checks in `crates/disk-core/src/guards.rs` apply to both the desktop app and CLI and cannot be overridden by any recognizer:

- **Hard-denied paths (never deleted or trashed):** `/`, `/Users`, your home folder, `~/Library`, `/Volumes`, any volume root, `/System`, `/usr`, `/bin`, `/sbin`, `/Library`, `/Applications/Utilities`, `/Applications` and `~/Applications` themselves, core `~/Library/*` containers themselves, iCloud Drive (`~/Library/Mobile Documents`), cloud storage (`~/Library/CloudStorage`), `~/Library/Mail`, `~/Library/Messages`, `~/Library/Keychains`, `~/.ssh`, `~/.gnupg`, anything inside `.git`, Photos / Music / TV / iMovie / Final Cut libraries, and SIP-protected (`SF_RESTRICTED`) items.
- **Pre-execution re-verification:** Every item is re-checked right before running — path still exists, not a symlink, contains no git-tracked files (fails closed if `git` cannot answer), not used by any running process (fails closed if processes cannot be listed), and browsers/apps must be closed before erasure/uninstallation.
- **Conservative defaults:** Items changed in the last 7 days, user files, browser erasures, Trash, and Downloads are never preselected. Tools with official cleanup commands (uv, npm, pnpm, bun, Yarn, Homebrew, `simctl`, Docker) run their own commands; `docker system prune` is never run.
- **Journal & recovery:** Every action is logged to `broom.sqlite` with measured freed space and restore commands (`broom journal`, `broom wake`). Python virtualenvs record `pyvenv.cfg` and `pip freeze` before removal.
- **Local storage:** All local state lives in `~/Library/Application Support/Broom/` (`index-<volume-uuid>.bin`, `last-report.json`, `report-<volume-uuid>.json`, `broom.sqlite`), downloaded updates cache in `~/Library/Caches/com.broom.Broom/Updates`, and preferences in `com.broom.Broom`.

## Build and run from source

Broom is organized as a Rust 2024 edition Cargo workspace with four crates:

- `crates/disk-core` — Core engine: parallel `getattrlistbulk` scanner (`fastscan.rs`, `BRMIDX04`), FSEvents live index (`live_index.rs`), APFS shared-block accounting (`shared_accounting.rs`), recognizers (`recognizers/`), System Scan (`system_scan.rs`), Startup Items (`startup.rs`), hard safety guards (`guards.rs`), executor (`reclaim.rs`), SQLite store (`store.rs`), updater (`update.rs`), and privileged helper protocol (`privileged.rs`).
- `crates/broom-app` — Native macOS desktop app built with `gpui-kit` 0.13 (binary `broom-app`, window title **Broom**).
- `crates/broom` — Command-line interface (binary `broom`, bundled at `Broom.app/Contents/Helpers/broom`).
- `crates/helper` — Privileged root helper daemon (`broom-helper`) and `com.broom.Broom.helper.plist`.

> Note: On macOS case-insensitive APFS volumes, `Broom` and `broom` would collide in `target/`, so the desktop binary is named `broom-app` while the CLI binary is `broom`.

```sh
git clone https://github.com/nanyuantingfeng/broom.git
cd broom

# Type-check and lint all targets
make check                                      # cargo check --workspace --all-targets
cargo clippy --workspace --all-targets

# Run core engine unit and integration tests
make test                                       # cargo test -p disk-core

# Build release binaries for the entire workspace
cargo build --release --workspace

# Build macOS application bundle (outputs build/Broom.app)
make app                                        # ./scripts/bundle.sh --release
open build/Broom.app

# Package DMG, updater ZIP, standalone CLI ZIP, and SHA256SUMS (outputs build/release/)
make release-pkg                                # ./scripts/package-release.sh

# Try the desktop UI in demo mode (no disk access)
make demo                                       # cargo run -p broom-app -- --demo

# Run the desktop UI against your real disk
make run                                        # cargo run --release -p broom-app

# Run the CLI
cargo run --release -p broom -- --help
./target/release/broom things
```

## Release & Homebrew Tap

Pushing a semver tag matching `v*` (for example `git tag -a v0.0.1 -m "Broom v0.0.1" && git push origin v0.0.1`) runs `.github/workflows/release.yml`, which:

1. Validates that the tag matches `Cargo.toml` and `crates/broom-app/Info.plist`, then runs Clippy and `disk-core` tests.
2. Builds native release binaries on `macos-15` (`aarch64-apple-darwin`) and `macos-15-intel` (`x86_64-apple-darwin`) and combines them into universal macOS binaries via `lipo`.
3. Assembles, signs (Developer ID + Apple notarization when secrets are configured, otherwise ad-hoc), and packages `Broom-<version>.dmg`, `Broom-<version>.zip`, `broom-<version>-macos.zip`, and `SHA256SUMS` onto GitHub Releases.
4. Renders `Casks/broom.rb` and `Formula/broom.rb` from `packaging/homebrew/` and pushes them to [nanyuantingfeng/homebrew-tap](https://github.com/nanyuantingfeng/homebrew-tap) for stable releases.

| Secret | Required? | Purpose |
| --- | --- | --- |
| `HOMEBREW_TAP_TOKEN` | For Homebrew auto-publish | PAT with `contents: write` on `nanyuantingfeng/homebrew-tap` |
| `APPLE_CERTIFICATE_P12_BASE64`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGN_IDENTITY` | Optional (Developer ID signing) | Base64 `.p12` Developer ID Application cert, password, and signing identity |
| `APPLE_NOTARY_KEY_BASE64`, `APPLE_NOTARY_KEY_ID`, `APPLE_NOTARY_ISSUER_ID` | Optional (Apple notarization) | Base64 App Store Connect API `.p8` key, Key ID, and Issuer ID |
| `APPLE_TEAM_ID` | Optional | Pin `BROOM_TEAM_ID` at compile time for updater verification (otherwise auto-detected from app signature) |

## Contributing & Community

- [Contributing Guide](CONTRIBUTING.md) ([简体中文](CONTRIBUTING.zh-CN.md))
- [Code of Conduct](CODE_OF_CONDUCT.md)
- [Security Policy](SECURITY.md)
- [Changelog](CHANGELOG.md)

## Acknowledgments

- Originally inspired by [suck-my-disk](https://github.com/kadaliao/suck-my-disk).
- Desktop UI built with [gpui-kit](https://crates.io/crates/gpui-kit).

## License

MIT License. See [LICENSE](LICENSE).
