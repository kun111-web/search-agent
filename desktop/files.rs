//! File actions are requested by the local toolbar, native context menu or
//! WebView2's download manager. Remote pages have no file IPC.
mod session;
mod store;
mod transfer;
use crate::{
    app::{App, dispatch},
    browser::{blob_allowed, valid_address},
    platform,
};
use anyhow::{Context, Result, ensure};
use search_agent::webview::View;

use session::LinkEvent;
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use store::{Kind, Saved};
pub use transfer::Downloads;
use windows::{
    Win32::{
        Foundation::HWND,
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::*},
    },
    core::{HSTRING, w},
};

pub fn bind(view: &View, id: u64, downloads: &Path) -> Result<()> {
    transfer::bind(view, downloads, move |update| {
        dispatch(move |app| {
            let started = matches!(update, transfer::Update::Start(..));
            let result = app.files.apply(id, update);
            if app.closing {
                app.files.shutdown();
                return;
            }
            if let Some(result) = result {
                if !app.files.busy(id) {
                    app.check_download_popup(id);
                }
                app.finished(result);
            } else if started {
                app.notice("progress", "正在下载文件…");
            }
        })
    })?;
    session::monitor(view, move |event| {
        dispatch(move |app| {
            if app.closing {
                return;
            }
            let Some(tab) = app.browser.get_mut(id) else {
                return;
            };
            match event {
                LinkEvent::Document(url) => {
                    if valid_address(&url) {
                        tab.document = Some(url);
                    }
                }
                LinkEvent::Blob(url) => {
                    if tab.page().is_none_or(|v| v.source() != url) {
                        return;
                    }
                    // Normal same-tab Blob navigation is handled before the
                    // creating document is released. Only popup previews still
                    // have an independent opener from which to request the Blob.
                    if let Some(opener) = tab.opener
                        && app.download_link(opener, &url).is_ok()
                    {
                        app.dismiss_download_popup(id, opener);
                    } else {
                        app.notice("error", "请回到原网页重新下载文件。");
                    }
                }
                LinkEvent::Context(source, url) => {
                    if let Some(view) = tab.page()
                        && valid_address(&source)
                        && (valid_address(&url) || blob_allowed(&url, &source))
                    {
                        session::request_context(view, source, url, |ok| {
                            if !ok {
                                dispatch(|app| {
                                    app.notice(
                                        "error",
                                        "无法确认原始附件链接，请回到网页重新右键下载。",
                                    )
                                });
                            }
                        });
                        app.notice("progress", "正在使用当前登录态请求文件…");
                    } else {
                        app.notice("error", "此链接不能作为文件下载，请点击网页中的附件入口。");
                    }
                }
                LinkEvent::Error(text) => app.notice("error", text),
            }
        })
    })
}

fn edge_arguments(path: &Path) -> Result<(PathBuf, String)> {
    let target = store::edge_target(path).context("需要本地 PDF 路径")?;
    let executable = ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|base| PathBuf::from(base).join(r"Microsoft\Edge\Application\msedge.exe"))
        .find(|exe| exe.is_absolute() && exe.is_file())
        .context("未找到 Edge")?;
    Ok((executable, target.to_string()))
}
fn open_edge(path: &Path) -> Result<()> {
    let (executable, target) = edge_arguments(path)?;
    Command::new(executable)
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

fn shell_open(hwnd: HWND, path: &Path) -> Result<()> {
    let code = unsafe {
        ShellExecuteW(
            Some(hwnd),
            w!("open"),
            &HSTRING::from(path.as_os_str()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    ensure!(code.0 as isize > 32, "无法打开，请查看下载文件夹。");
    Ok(())
}

impl App {
    fn dismiss_download_popup(&mut self, id: u64, opener: u64) {
        let active = self.browser.active == id;
        self.close_tab(id);
        if active {
            self.activate(opener);
        }
    }
    fn check_download_popup(&mut self, id: u64) {
        let Some(tab) = self.browser.get_mut(id) else {
            return;
        };
        if tab.close_after_download.take() == Some(tab.nav_id) {
            if let Some(opener) = tab.opener {
                self.dismiss_download_popup(id, opener);
            } else {
                self.close_tab(id);
            }
            return;
        }
        let Some(opener) = tab.opener else { return };
        let Some(view) = tab.page() else { return };
        let nav = tab.nav_id;
        let _ = session::inspect_empty_popup(view, move |blank| {
            if !blank {
                return;
            }
            dispatch(move |app| {
                if app.closing || app.browser.get(opener).is_none() {
                    return;
                }
                if let Some(tab) = app.browser.get(id)
                    && !tab.loading
                    && tab.nav_id == nav
                    && tab.opener == Some(opener)
                    && tab.page().is_some_and(session::untouched)
                {
                    app.dismiss_download_popup(id, opener);
                }
            })
        });
    }
    pub fn files_menu(&mut self) -> Result<()> {
        ensure!(self.can_show_windows(), "隐藏模式下请使用文件测试命令");
        let tab = self.browser.get(self.browser.active);
        let id = platform::popup(
            self.hwnd(),
            &[
                (
                    1,
                    "在 Edge 中打开当前 PDF",
                    tab.is_some_and(|t| t.document.is_some()),
                ),
                (
                    2,
                    "将当前网页保存为 PDF 并在 Edge 打开",
                    tab.is_some_and(|t| valid_address(&t.url)),
                ),
                (0, "", false),
                (3, "打开下载文件夹", true),
            ],
        )?;
        self.file_action(id)
    }
    pub fn file_action(&mut self, id: usize) -> Result<()> {
        match id {
            0 => Ok(()),
            1 => {
                let tab = self
                    .browser
                    .get(self.browser.active)
                    .context("请先打开网页")?;
                let link = tab.document.clone().context("当前网页未识别到 PDF")?;
                self.download_link(tab.id, &link)
            }
            2 => {
                let view = self.browser.current().context("请先打开网页")?;
                ensure!(valid_address(&view.source()), "请先打开网页");
                transfer::print(view, &self.downloads, move |result| {
                    dispatch(move |app| app.finished(result))
                })
                .map_err(|_| anyhow::anyhow!("当前网页无法导出 PDF，请检查下载目录或稍后再试。"))?;
                self.notice("progress", "正在将当前网页保存为 PDF…");
                Ok(())
            }
            3 => {
                std::fs::create_dir_all(&self.downloads).context("无法打开下载文件夹")?;
                if !self.isolated {
                    shell_open(self.hwnd(), &self.downloads)?;
                }
                Ok(())
            }
            _ => anyhow::bail!("未知文件操作"),
        }
    }
    pub fn download_link(&mut self, id: u64, url: &str) -> Result<()> {
        let view = self
            .browser
            .get(id)
            .and_then(|t| t.page())
            .context("请先打开网页")?;
        let origin = view.source();
        ensure!(
            valid_address(&origin) && (valid_address(url) || blob_allowed(url, &origin)),
            "请点击网页中的附件入口"
        );
        session::request(view, &origin, url, |ok| {
            if !ok {
                dispatch(|app| app.notice("error", "无法请求文件，请重新打开附件所在页面后重试。"));
            }
        })?;
        self.notice("progress", "正在使用当前登录态请求文件…");
        Ok(())
    }
    fn finished(&mut self, result: Result<Saved, &'static str>) {
        if self.closing {
            return;
        }
        let file = match result {
            Ok(file) => file,
            Err(text) => {
                self.notice("error", text);
                return;
            }
        };
        let name = file.path.file_name().unwrap_or_default().to_string_lossy();
        #[cfg(feature = "desktop-qa")]
        if file.kind == Kind::Pdf && self.isolated {
            self.qa.edge_open = edge_arguments(&file.path).ok();
        }
        if file.kind == Kind::Pdf && !self.isolated {
            if open_edge(&file.path).is_ok() {
                self.notice("completed", &format!("已交给 Edge 打开：{name}"));
            } else {
                self.notice("error", "PDF 已保存，但未能打开 Edge，请查看下载文件夹。");
            }
            return;
        }
        self.notice("completed", &format!("文件已保存：{name}"));
        if file.kind == Kind::Document && !self.isolated {
            let text = HSTRING::from(format!(
                "文件已下载：{name}\n\n仅在信任文件来源时打开。\n选择“是”使用关联程序打开文件，“否”打开下载文件夹，“取消”关闭。"
            ));
            let result = unsafe {
                MessageBoxW(
                    Some(self.hwnd()),
                    &text,
                    w!("Search Agent · 文件已下载"),
                    MB_YESNOCANCEL | MB_DEFBUTTON3 | MB_ICONINFORMATION,
                )
            };
            let path = match result {
                IDYES => &file.path,
                IDNO => &self.downloads,
                _ => return,
            };
            if shell_open(self.hwnd(), path).is_err() {
                self.notice("error", "文件已保存，但打开失败，请查看下载文件夹。");
            }
        }
    }
}
