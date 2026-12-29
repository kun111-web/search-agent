//! Search Agent 桌面与本地业务。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// An installer probe should only attempt Runtime repair for a failure to
/// initialize the browser, never for a storage, profile or window error.
pub const RUNTIME_FAILURE: u8 = 32;
pub const PROFILE_NAME: &str = "Search Agent Rust";
pub const BACKUP_FOLDER: &str = "Search Agent Rust Backups";
pub const WEBVIEW_FOLDER: &str = "Search Agent Rust WebView2";
pub const SETUP_FOLDER: &str = "Search Agent Rust Setup";
pub const SHORTCUT: &str = "Search Agent Rust.lnk";
pub mod commands;
pub mod engine;
#[cfg(target_os = "macos")]
mod macos;
pub mod navigation;
pub mod panels;
pub mod scripts;
pub mod storage;
pub mod updates;
#[cfg(windows)]
pub mod webview;
