use super::store::{Saved, Stage, WRITE_ERROR, is_pdf, pdf_path};
use anyhow::Result;
use indexmap::IndexMap;
use search_agent::webview::{View, wide};
use std::{
    path::{Path, PathBuf},
    rc::Rc,
};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::core::{HSTRING, Interface};

pub enum Update {
    Start(Stage, ICoreWebView2DownloadOperation),
    Finish(PathBuf, bool),
    Error(&'static str),
}

#[derive(Default)]
pub struct Downloads {
    running: IndexMap<PathBuf, (u64, Stage, ICoreWebView2DownloadOperation)>,
}

impl Downloads {
    pub fn busy(&self, tab: u64) -> bool {
        self.running.values().any(|(id, _, _)| *id == tab)
    }
    pub fn idle(&self) -> bool {
        self.running.is_empty()
    }
    pub fn cancel_tab(&mut self, tab: u64) {
        self.stop(Some(tab));
    }
    pub fn shutdown(&mut self) {
        self.stop(None);
    }
    fn stop(&mut self, only: Option<u64>) {
        self.running.retain(|_, (id, _file, op)| {
            if only.is_some_and(|tab| tab != *id) {
                return true;
            }
            unsafe {
                let _ = op.Cancel();
            }
            false
        });
    }
    pub fn apply(&mut self, tab: u64, update: Update) -> Option<Result<Saved, &'static str>> {
        match update {
            Update::Error(text) => Some(Err(text)),
            Update::Start(stage, op) => {
                self.running.insert(stage.path.clone(), (tab, stage, op));
                None
            }
            Update::Finish(key, ok) => {
                let (position, _, (owner, stage, op)) = self.running.shift_remove_full(&key)?;
                // Runtime retries can produce several Starting events but only one
                // terminal event. Drop only prior empty attempts at this same target.
                if !ok && position > 0 {
                    let url = unsafe { wide(|p| op.Uri(p)) };
                    let mut index = 0;
                    self.running.retain(|path, (origin, _, other)| {
                        index += 1;
                        if index > position
                            || *origin != owner
                            || url.is_empty()
                            || path.file_name() != key.file_name()
                        {
                            return true;
                        }
                        let mut bytes = 0;
                        unsafe {
                            if other.BytesReceived(&mut bytes).is_err()
                                || bytes != 0
                                || wide(|p| other.Uri(p)) != url
                            {
                                return true;
                            }
                        }
                        !path.parent().is_some_and(|dir| {
                            std::fs::read_dir(dir).is_ok_and(|mut files| files.next().is_none())
                        })
                    });
                }
                if !ok {
                    let mut reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON::default();
                    unsafe {
                        let _ = op.InterruptReason(&mut reason);
                        let _ = op.Cancel();
                    }
                    #[cfg(feature = "desktop-qa")]
                    eprintln!("WebView2 download interruption {}", reason.0);
                    return Some(Err(match reason {
                        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_ACCESS_DENIED
                        | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_FAILED => WRITE_ERROR,
                        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_NAME_TOO_LONG => {
                            "文件名或保存路径过长，请缩短下载目录路径。"
                        }
                        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_NO_SPACE => {
                            "磁盘剩余空间不足，请腾出空间后重试。"
                        }
                        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_BLOCKED_BY_POLICY
                        | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_MALICIOUS
                        | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_SECURITY_CHECK_FAILED => {
                            "文件未通过系统安全检查，已停止下载。"
                        }
                        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_CONTENT_LENGTH_MISMATCH
                        | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_TOO_SHORT => {
                            "文件下载失败，收到的内容不完整，请稍后重试。"
                        }
                        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_FORBIDDEN
                        | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_UNAUTHORIZED => {
                            "没有访问权限，请回到网站检查登录状态。"
                        }
                        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED => "文件下载已取消。",
                        _ => "文件下载失败，请检查登录状态或网络后重试。",
                    }));
                }
                Some(stage.finish())
            }
        }
    }
}

type Emit = Rc<dyn Fn(Update)>;
fn begin(args: &ICoreWebView2DownloadStartingEventArgs, dir: &Path, emit: &Emit) -> Result<()> {
    unsafe {
        let op = args.DownloadOperation()?;
        let url = wide(|p| op.Uri(p));
        let name = wide(|p| args.ResultFilePath(p));
        let pdf = is_pdf(&wide(|p| op.MimeType(p)), &url) || pdf_path(&url);

        let stage = Stage::new(dir, &name, pdf)?;
        args.SetResultFilePath(&HSTRING::from(stage.path.as_os_str()))?;
        let key = stage.path.clone();
        let send = emit.clone();
        op.add_StateChanged(
            &StateChangedEventHandler::create(Box::new(move |sender, _| {
                if let Some(op) = sender {
                    let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
                    if op.State(&mut state).is_err()
                        || state != COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS
                    {
                        send(Update::Finish(
                            key.clone(),
                            state == COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED,
                        ));
                    }
                }
                Ok(())
            })),
            &mut 0,
        )?;
        emit(Update::Start(stage, op));
    }
    Ok(())
}

pub fn bind(view: &View, dir: &Path, emit: impl Fn(Update) + 'static) -> Result<()> {
    let dir = dir.to_path_buf();
    let emit: Emit = Rc::new(emit);
    unsafe {
        view.web.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args
                    && (args.SetHandled(true).is_err() || begin(&args, &dir, &emit).is_err())
                {
                    args.SetCancel(true)?;
                    emit(Update::Error(WRITE_ERROR));
                }
                Ok(())
            })),
            &mut 0,
        )?;
    }
    Ok(())
}

pub fn print(
    view: &View,
    dir: &Path,
    done: impl FnOnce(Result<Saved, &'static str>) + 'static,
) -> Result<()> {
    let title = view.title();
    let name = if title.is_empty() || title.contains("://") {
        "网页"
    } else {
        &title
    };
    let stage = Stage::new(dir, name, true)?;
    unsafe {
        let print = view.web.cast::<ICoreWebView2_7>()?;
        let settings = print
            .Environment()?
            .cast::<ICoreWebView2Environment6>()?
            .CreatePrintSettings()?;
        settings.SetShouldPrintBackgrounds(true)?;
        let target = HSTRING::from(stage.path.as_os_str());
        print.PrintToPdf(
            &target,
            &settings,
            &PrintToPdfCompletedHandler::create(Box::new(move |hr, ok| {
                done(if hr.is_ok() && ok {
                    stage.finish()
                } else {
                    Err("当前网页无法导出 PDF，请检查磁盘空间并等待页面加载完后重试。")
                });
                Ok(())
            })),
        )?;
    }
    Ok(())
}
