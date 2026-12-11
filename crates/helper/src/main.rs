//! Broom's helper. launchd starts it as root when the app connects, and it quits once
//! nobody has asked for anything for a while. See `disk_core::privileged` for what it does and for
//! whom.

fn main() {
    disk_core::privileged::helper_main();
}
