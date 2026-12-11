# Security Policy

Broom deletes files, runs cleanup commands, erases browser databases, toggles
macOS startup services, and ships an optional privileged root helper for
uninstalling system-owned apps. Security and data-safety issues are taken very
seriously.

## Supported Versions

| Version | Supported |
| --- | --- |
| `0.0.x` | Yes |

## Reporting a Vulnerability

**Please do not report security vulnerabilities through public GitHub issues.**

Instead, report them privately using GitHub Security Advisories:

- https://github.com/nanyuantingfeng/broom/security/advisories/new

Please include as much of the following as possible:

- A clear description of the vulnerability and its potential impact (for example:
  bypassing `guards::is_denied`, symlink/TOCTOU races, privilege escalation in
  `broom-helper`, command injection, or update signature bypass).
- Step-by-step reproduction instructions or a minimal proof of concept.
- Affected Broom version, macOS version, and architecture (Apple silicon / Intel).

We aim to acknowledge reports within 72 hours and coordinate a fix and
disclosure timeline with you.

## Security Model & High-Risk Areas

When auditing or contributing to Broom, pay special attention to these
boundaries:

- **Hard safety guards (`crates/disk-core/src/guards.rs`)**: Path deny lists,
  symlink rejection, git-tracked file fail-closed checks, running-process
  checks, and SIP (`SF_RESTRICTED`) checks must never be bypassable by any
  recognizer or UI action.
- **Privileged helper (`crates/helper/`, `crates/disk-core/src/privileged.rs`)**:
  Verifies caller code signature (`com.broom.Broom`, Apple anchor, matching Team
  ID) and `admin` group membership, restricts moves to `/Applications` bundles
  into the caller's own Trash on the same volume, and uses `renameatx_np` with
  `RENAME_EXCL | RENAME_NOFOLLOW_ANY`.
- **Self-updater (`crates/disk-core/src/update.rs`)**: Verifies `SHA256SUMS`,
  strict `SecStaticCodeCheckValidity` against Developer ID + notarization, and
  monotonic version increase before atomic `RENAME_SWAP`.
- **Browser erasure (`crates/disk-core/src/foreign_db.rs`)**: Only erases
  explicitly selected items while the browser is closed, inside an exclusive
  SQLite transaction with `PRAGMA secure_delete = ON` followed by `VACUUM`.
