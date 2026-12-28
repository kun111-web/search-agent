#![cfg_attr(not(feature = "desktop-qa"), windows_subsystem = "windows")]

mod app;
mod browser;
mod files;
mod ipc;
mod orb;
mod platform;
mod probe;
#[cfg(feature = "desktop-qa")]
mod qa;
mod ui;

use anyhow::{Context, Result};
use std::{path::PathBuf, process::ExitCode};

/// The setup probe is deliberately closed over a newly created profile. It cannot be
/// given a data path and will refuse to interact with any existing installation.
struct Profile {
    store: search_agent::storage::Store,
    web: PathBuf,
    downloads: PathBuf,
    mode: Mode,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Desktop,
    Smoke,
    WaitClose,
    #[cfg(feature = "desktop-qa")]
    QA,
}

impl Profile {
    fn new(root: Option<PathBuf>, mode: Mode) -> Result<Self> {
        let (dir, local, dl) = match root {
            Some(p) => (p.join("Roaming"), p.join("Local"), p.join("Downloads")),
            None => (
                dirs::config_dir().context("找不到应用数据目录")?,
                dirs::data_local_dir().context("找不到浏览器资料目录")?,
                dirs::download_dir()
                    .or_else(|| dirs::home_dir().map(|p| p.join("Downloads")))
                    .context("找不到下载目录")?,
            ),
        };
        Ok(Self {
            store: search_agent::storage::Store::new(
                dir.join(search_agent::PROFILE_NAME),
                dir.join(search_agent::BACKUP_FOLDER),
            ),
            web: local.join(search_agent::WEBVIEW_FOLDER),
            downloads: dl.join(search_agent::PROFILE_NAME),
            mode,
        })
    }
}

fn start(args: &[String]) -> Result<()> {
    if args.first().is_some_and(|a| a == "--setup-smoke") {
        // NSIS can already be several levels below a redirected TEMP. Keep
        // this disposable profile short for WebView2 and Windows file APIs.
        let target = tempfile::Builder::new().prefix("sa-").tempdir()?;
        let mode = if args.get(1).is_some_and(|a| a == "--wait-close") {
            Mode::WaitClose
        } else {
            Mode::Smoke
        };
        let root = target.path();
        let probe = Profile {
            store: search_agent::storage::Store::new(root.join("d"), root.join("b")),
            web: root.join("w"),
            downloads: root.join("dl"),
            mode,
        };
        app::run(probe, false)?;
        return Ok(());
    }
    #[cfg(feature = "desktop-qa")]
    {
        anyhow::ensure!(
            args.first().is_some_and(|s| s == "--qa"),
            "QA 构建只允许指定隔离用例"
        );
        let name = args.get(1).context("未指定测试用例")?;
        let root = qa::root(name)?;
        if args.get(2).is_some_and(|s| s == "--station") {
            qa::station::start(name)?;
        } else if args.get(2).is_some_and(|s| s == "--hidden-desktop") {
            qa::station::desktop(name)?;
        }
        app::run(Profile::new(Some(root), Mode::QA)?, false)?;
        Ok(())
    }
    #[cfg(not(feature = "desktop-qa"))]
    {
        let recovered = args.first().is_some_and(|s| s == "--recovered");
        if let Some(recover) = app::run(Profile::new(None, Mode::Desktop)?, recovered)? {
            let mut next = std::process::Command::new(std::env::current_exe()?);
            if recover {
                next.arg("--recovered");
            }
            next.spawn().context("请手动重新打开 Search Agent")?;
        }
        Ok(())
    }
}

fn main() -> ExitCode {
    let args = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    if let Err(e) = start(&args) {
        if !cfg!(feature = "desktop-qa") && args.first().is_none_or(|v| v != "--setup-smoke") {
            platform::alert(None, &format!("无法正常启动或退出 Search Agent。\n{e:#}"));
        }
        #[cfg(feature = "desktop-qa")]
        eprintln!("{e:#}");
        if args.first().is_some_and(|v| v == "--setup-smoke") && e.is::<app::WebViewStart>() {
            return ExitCode::from(search_agent::RUNTIME_FAILURE);
        }
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
