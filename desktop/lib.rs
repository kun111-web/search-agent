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
pub mod engine;
pub mod storage;
pub mod webview;
