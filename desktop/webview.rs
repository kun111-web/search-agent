//! STA-only WebView2 ownership. No controller or COM reference crosses the event loop.
use anyhow::{Context, Result, anyhow, ensure};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::{Rc, Weak},
    sync::mpsc,
    time::{Duration, Instant},
};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    Win32::{
        Foundation::{HWND, RECT},
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
    core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, w},
};

/// Every window and view must be destroyed before the apartment.
pub struct Apartment(std::marker::PhantomData<Rc<()>>);

impl Apartment {
    pub fn enter() -> Result<Self> {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        }
        Ok(Self(std::marker::PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

pub fn wide(f: impl FnOnce(*mut PWSTR) -> windows::core::Result<()>) -> String {
    let mut p = PWSTR::null();
    let ok = f(&mut p).is_ok();
    let value = CoTaskMemPWSTR::from(p);
    if ok { value.to_string() } else { String::new() }
}

pub fn flag(f: impl FnOnce(*mut BOOL) -> windows::core::Result<()>) -> bool {
    let mut b = BOOL::default();
    f(&mut b).is_ok() && b.as_bool()
}

/// Called during bootstrap and isolated tests only, never from a WebView2 callback.
pub fn pump_until<T>(timeout: Duration, mut ready: impl FnMut() -> Option<T>) -> Result<T> {
    let until = Instant::now() + timeout;
    loop {
        if let Some(result) = ready() {
            return Ok(result);
        }
        ensure!(Instant::now() < until, "等待 WebView2 超时");
        unsafe {
            let mut msg = MSG::default();
            if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    PostQuitMessage(msg.wParam.0 as i32);
                    anyhow::bail!("窗口已关闭");
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            } else {
                MsgWaitForMultipleObjectsEx(None, 15, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    }
}

pub fn environment(path: &Path) -> Result<ICoreWebView2Environment> {
    std::fs::create_dir_all(path)?;
    let options = CoreWebView2EnvironmentOptions::default();
    // Keep monitored pages responsive while another tab or the floating panel is active.
    // This leaves site isolation, certificate checks and the sandbox enabled.
    unsafe {
        options.set_additional_browser_arguments(
            "--disable-background-timer-throttling --disable-renderer-backgrounding --disable-backgrounding-occluded-windows".into()
        );
        options.set_language("zh-CN".into());
    }
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let (tx, rx) = mpsc::channel();
    let done = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |hr, env| {
        let _ = tx.send(hr.map(|_| env));
        Ok(())
    }));
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(path.as_os_str()),
            &options,
            &done,
        )
        .context("请检查 Microsoft Edge WebView2 Runtime 安装")?;
    }
    pump_until(Duration::from_secs(35), || rx.try_recv().ok())??.context("WebView2 环境未创建")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Toolbar,
    Collector,
    Orb,
    Page,
}

pub struct View {
    pub control: ICoreWebView2Controller,
    pub web: ICoreWebView2,
    pub role: Role,
    frames: Frames,
    presented: Cell<Option<bool>>,
}

impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            let _ = self.control.Close();
        }
    }
}

type Frames = Rc<RefCell<Vec<ICoreWebView2Frame>>>;
type WeakFrames = Weak<RefCell<Vec<ICoreWebView2Frame>>>;

fn add_frame(
    list: &WeakFrames,
    args: Option<ICoreWebView2FrameCreatedEventArgs>,
) -> windows::core::Result<()> {
    let (Some(items), Some(args)) = (list.upgrade(), args) else {
        return Ok(());
    };
    unsafe {
        let frame = args.Frame()?;
        if items.borrow().len() >= 128 {
            return Ok(());
        }
        let weak = list.clone();
        frame.add_Destroyed(
            &FrameDestroyedEventHandler::create(Box::new(move |frame, _| {
                if let (Some(items), Some(frame)) = (weak.upgrade(), frame) {
                    items.borrow_mut().retain(|f| *f != frame);
                }
                Ok(())
            })),
            &mut 0,
        )?;
        if let Ok(nested) = frame.cast::<ICoreWebView2Frame7>() {
            let weak = list.clone();
            let _ = nested.add_FrameCreated(
                &FrameChildFrameCreatedEventHandler::create(Box::new(move |_, event| {
                    add_frame(&weak, event)
                })),
                &mut 0,
            );
        }
        items.borrow_mut().push(frame);
    }
    Ok(())
}

impl View {
    /// Asynchronous for tabs and popups. The completion callback queues work on the STA.
    pub fn begin(
        env: &ICoreWebView2Environment,
        hwnd: HWND,
        role: Role,
        finish: impl FnOnce(Result<View>) + 'static,
    ) -> Result<()> {
        let callback =
            CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |hr, c| {
                let result = hr
                    .map_err(anyhow::Error::from)
                    .and_then(|_| c.context("WebView2 未返回控制器"))
                    .and_then(|controller| Self::configure(controller, role));
                finish(result);
                Ok(())
            }));
        unsafe {
            env.CreateCoreWebView2Controller(hwnd, &callback)?;
        }
        Ok(())
    }

    pub fn open(env: &ICoreWebView2Environment, hwnd: HWND, role: Role) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        Self::begin(env, hwnd, role, move |result| {
            let _ = tx.send(result);
        })?;
        pump_until(Duration::from_secs(30), || rx.try_recv().ok())?
    }

    fn configure(control: ICoreWebView2Controller, role: Role) -> Result<Self> {
        unsafe {
            let web = control.CoreWebView2()?;
            let frames = Rc::new(RefCell::new(Vec::new()));
            let view = Self {
                control,
                web,
                role,
                frames,
                presented: Cell::new(None),
            };
            let trusted = role != Role::Page;
            let settings = view.web.Settings()?;
            settings.SetAreHostObjectsAllowed(false)?;
            settings.SetIsWebMessageEnabled(trusted)?;
            settings.SetAreDevToolsEnabled(!trusted)?;
            settings.SetIsStatusBarEnabled(!trusted)?;
            settings.SetIsZoomControlEnabled(!trusted)?;
            settings.SetAreDefaultContextMenusEnabled(!trusted)?;
            if let Ok(s) = settings.cast::<ICoreWebView2Settings4>() {
                s.SetIsPasswordAutosaveEnabled(false)?;
                s.SetIsGeneralAutofillEnabled(false)?;
            }
            if role == Role::Orb {
                view.control
                    .cast::<ICoreWebView2Controller2>()?
                    .SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                        A: 0,
                        R: 0,
                        G: 0,
                        B: 0,
                    })?;
            }
            if trusted {
                // NavigateToString is the sole local document. Never let it navigate away,
                // embed another site, open a popup, or load arbitrary user files.
                let loaded = std::cell::Cell::new(false);
                view.web.add_NavigationStarting(
                    &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                        if let Some(a) = args {
                            let uri = wide(|p| a.Uri(p));
                            if loaded.replace(true)
                                || !(uri == "about:blank"
                                    || uri.starts_with("data:text/html;charset=utf-8;base64,"))
                            {
                                a.SetCancel(true)?;
                            }
                        }
                        Ok(())
                    })),
                    &mut 0,
                )?;
                view.web.add_FrameNavigationStarting(
                    &NavigationStartingEventHandler::create(Box::new(|_, args| {
                        if let Some(a) = args {
                            a.SetCancel(true)?;
                        }
                        Ok(())
                    })),
                    &mut 0,
                )?;
                view.web.add_NewWindowRequested(
                    &NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                        if let Some(a) = args {
                            a.SetHandled(true)?;
                        }
                        Ok(())
                    })),
                    &mut 0,
                )?;
            } else {
                let frames = Rc::downgrade(&view.frames);
                view.web.cast::<ICoreWebView2_4>()?.add_FrameCreated(
                    &FrameCreatedEventHandler::create(Box::new(move |_, event| {
                        add_frame(&frames, event)
                    })),
                    &mut 0,
                )?;
            }
            view.control.SetIsVisible(false)?;
            Ok(view)
        }
    }

    pub fn bounds(&self, rect: RECT, visible: bool) -> Result<()> {
        unsafe {
            self.control.SetBounds(rect)?;
        }
        self.present(visible)
    }

    /// A low memory target permits scripts, observers and network activity.
    /// Suspending a hidden WebView would stop monitoring a selected source.
    pub fn present(&self, visible: bool) -> Result<()> {
        if self.presented.get() == Some(visible) {
            return Ok(());
        }
        unsafe {
            self.control.SetIsVisible(visible)?;
            if let Ok(v) = self.web.cast::<ICoreWebView2_19>() {
                let _ = v.SetMemoryUsageTargetLevel(if visible {
                    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
                } else {
                    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
                });
            }
            self.presented.set(Some(visible));
        }
        Ok(())
    }

    pub fn show_html(&self, html: &str) -> Result<()> {
        unsafe {
            self.web.NavigateToString(&HSTRING::from(html))?;
        }
        Ok(())
    }

    pub fn navigate(&self, url: &str) -> Result<()> {
        ensure!(self.role == Role::Page, "禁止本地面板外部导航");
        unsafe {
            self.web.Navigate(&HSTRING::from(url))?;
        }
        Ok(())
    }

    pub fn send(&self, payload: &impl serde::Serialize) -> Result<()> {
        ensure!(
            self.role != Role::Page && self.source() == "about:blank",
            "界面来源无效"
        );
        unsafe {
            self.web
                .PostWebMessageAsJson(&HSTRING::from(serde_json::to_string(payload)?))?;
        }
        Ok(())
    }

    pub fn source(&self) -> String {
        unsafe { wide(|p| self.web.Source(p)) }
    }
    pub fn title(&self) -> String {
        unsafe { wide(|p| self.web.DocumentTitle(p)) }
    }

    pub fn frames(&self) -> Vec<ICoreWebView2Frame2> {
        self.frames
            .borrow()
            .iter()
            .filter_map(|f| f.cast().ok())
            .collect()
    }

    pub fn eval(&self, script: &str, callback: impl FnOnce(Value) + 'static) -> Result<()> {
        Self::execute(&self.web, None, script, callback)
    }

    pub fn execute(
        web: &ICoreWebView2,
        frame: Option<&ICoreWebView2Frame2>,
        script: &str,
        callback: impl FnOnce(Value) + 'static,
    ) -> Result<()> {
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |hr, data| {
            let value = if hr.is_ok() && data.len() <= 8 * 1024 * 1024 {
                serde_json::from_str(&data).unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            callback(value);
            Ok(())
        }));
        let code = HSTRING::from(script);
        unsafe {
            match frame {
                Some(f) => f.ExecuteScript(&code, &handler)?,
                None => web.ExecuteScript(&code, &handler)?,
            }
        }
        Ok(())
    }
}

/// Minimal real controller handshake used by setup. No production profile is opened.
pub fn smoke() -> Result<()> {
    let _sta = Apartment::enter()?;
    let dir = tempfile::Builder::new()
        .prefix("search-agent-check-")
        .tempdir()?;
    let hwnd = hidden_window()?;
    let mut pid = 0;
    let result = (|| {
        let env = environment(dir.path())?;
        let view = View::open(&env, hwnd, Role::Toolbar)?;
        unsafe {
            view.web.BrowserProcessId(&mut pid)?;
        }
        let (tx, rx) = mpsc::channel();
        unsafe {
            view.web.add_WebMessageReceived(
                &WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                    if let Some(a) = args
                        && wide(|p| a.Source(p)) == "about:blank"
                    {
                        let _ = tx.send(wide(|p| a.WebMessageAsJson(p)));
                    }
                    Ok(())
                })),
                &mut 0,
            )?;
        }
        view.show_html("<!doctype html><title>Search Agent</title><script>chrome.webview.postMessage(1234)</script>")?;
        let reply = pump_until(Duration::from_secs(12), || rx.try_recv().ok())?;
        ensure!(reply == "1234", "WebView2 启动验证失败");
        Ok(())
    })();
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    wait_browser_exit(pid);
    result
}

pub fn hidden_window() -> Result<HWND> {
    unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("Search Agent 检查"),
            WS_POPUP,
            -15000,
            -15000,
            900,
            680,
            None,
            None,
            None,
            None,
        )
        .map_err(|_| anyhow!("创建后台窗口失败"))
    }
}

/// Only wait for the browser which belongs to our private user-data directory.
pub fn wait_browser_exit(pid: u32) {
    use windows::Win32::{Foundation::CloseHandle, System::Threading::*};
    if pid == 0 {
        return;
    }
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = pump_until(Duration::from_secs(4), || {
                (WaitForSingleObject(h, 0).0 == 0).then_some(())
            });
            let _ = CloseHandle(h);
        }
    }
}
