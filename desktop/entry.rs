#![cfg_attr(
    all(windows, not(feature = "desktop-qa")),
    windows_subsystem = "windows"
)]

#[cfg(windows)]
include!("main.rs");

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "This is a Windows target. Run cargo xtask dist from the project root for a native package."
    );
    std::process::exit(2);
}
