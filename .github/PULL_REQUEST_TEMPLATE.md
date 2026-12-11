## Summary

<!-- Briefly describe what this PR changes and why. -->

## Type of Change

- [ ] Bug fix
- [ ] New feature or recognizer
- [ ] Documentation update
- [ ] Refactor / performance improvement
- [ ] Build / release / CI

## Safety & Quality Checklist

- [ ] `cargo fmt --all -- --check` passes
- [ ] `cargo clippy --workspace --all-targets` passes (no `unwrap()`, `todo!()`, or `dbg!()`)
- [ ] `cargo test -p disk-core` passes
- [ ] All user-facing strings use `disk_core::fmt::l("中文", "English")`
- [ ] Safety rules in `crates/disk-core/src/guards.rs` and `privacy::roots_to_skip()` remain intact
- [ ] If the binary index format changed, `MAGIC` in `crates/disk-core/src/fastscan.rs` was bumped
- [ ] Relevant documentation (`README.md`, `README.zh-CN.md`, `CHANGELOG.md`) updated

## Testing Notes

<!-- Describe how you verified this change (unit/integration tests, `--demo`, real disk check, etc.). -->
