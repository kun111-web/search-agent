use crate::{
    app::{App, dispatch},
    files, platform, ui,
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use search_agent::{
    engine::BrowserCommand,
    webview::{Role, View, flag, wide},
};
use serde_json::{Value, json};
use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};
use url::Url;
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    Win32::{
        Foundation::RECT,
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{HSTRING, Interface},
};

pub fn valid_address(raw: &str) -> bool {
    raw.len() <= 32768
        && !raw.chars().any(char::is_control)
        && Url::parse(raw).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.has_host()
                && u.username().is_empty()
                && u.password().is_none()
        })
}

pub fn normalize(input: &str) -> Option<String> {
    static HOST_PORT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:[\w-]+(?:\.[\w-]+)*|\[[0-9a-fA-F:]+\]):\d+(?:[/?#]|$)").unwrap()
    });
    static SCHEME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9+.-]*:").unwrap());
    static WEB: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:localhost|[\w-]+(?:\.[\w-]+)+|\[[0-9a-f:]+\])(?:[:/?#]|$)").unwrap()
    });
    let s = input.trim();
    if s.is_empty() || s.len() > 32768 || s.chars().any(char::is_control) {
        return None;
    }
    let port = HOST_PORT.is_match(s);
    if !port && SCHEME.is_match(s) {
        return valid_address(s)
            .then(|| Url::parse(s).ok().map(|u| u.to_string()))
            .flatten();
    }
    if port || WEB.is_match(s) {
        let mut url = Url::parse(&format!("https://{s}")).ok()?;
        let private = match url.host()? {
            url::Host::Ipv4(h) => h.is_private() || h.is_loopback() || h.is_unspecified(),
            url::Host::Ipv6(h) => h.is_loopback() || h.is_unique_local(),
            url::Host::Domain(s) => s == "localhost",
        };
        if private {
            url.set_scheme("http").ok()?;
        }
        return valid_address(url.as_str()).then(|| url.to_string());
    }
    let encoded: String = url::form_urlencoded::byte_serialize(s.as_bytes()).collect();
    Some(format!(
        "https://www.bing.com/search?q={}",
        encoded.replace('+', "%20")
    ))
}

pub fn same_page(a: &str, b: &str) -> bool {
    if let (Ok(a), Ok(b)) = (Url::parse(a), Url::parse(b)) {
        a.origin() == b.origin() && a.path() == b.path()
    } else {
        a == b
    }
}

pub fn blob_allowed(blob: &str, source: &str) -> bool {
    blob.starts_with("blob:")
        && valid_address(source)
        && Url::parse(blob)
            .ok()
            .zip(Url::parse(source).ok())
            .is_some_and(|(a, b)| a.origin() == b.origin())
}

pub struct Popup {
    args: ICoreWebView2NewWindowRequestedEventArgs,
    done: ICoreWebView2Deferral,
    opener: u64,
    activate: bool,
}
impl Drop for Popup {
    fn drop(&mut self) {
        unsafe {
            let _ = self.done.Complete();
        }
    }
}

pub struct Tab {
    pub id: u64,
    pub view: Option<View>,
    pub url: String,
    pub title: String,
    pub favicon: String,
    pub loading: bool,
    pub ready: bool,
    pub epoch: u64,
    pub waiting: Vec<(Instant, BrowserCommand)>,
    pub capture: Option<(Instant, u64, Option<ui::Call>)>,
    pub monitored_url: Option<String>,
    pub returning: bool,
    pub document: Option<String>,
    pub opener: Option<u64>,
    pub close_after_download: Option<u64>,
    pub crash_count: u8,
    pub last_crash: Option<Instant>,
    pub retry: Option<Instant>,
    pub nav_id: u64,
    home_nav: bool,
    prior: Option<(String, String, Option<String>)>,
}

impl Tab {
    pub fn page(&self) -> Option<&View> {
        self.view.as_ref()
    }
    pub fn as_json(&self) -> Value {
        let home = self.url.is_empty() || self.url == "about:blank";
        json!({"id":self.id.to_string(),"title":self.title,"url":self.url,
            "displayUrl":if home{""}else{&self.url},"favicon":self.favicon,
            "loading":self.loading,"isNewTab":home})
    }
}

#[derive(Default)]
pub struct BrowserState {
    pub tabs: Vec<Tab>,
    pub active: u64,
    pub sidebar: bool,
    pub defaults: Value,
    next_id: u64,
}
impl BrowserState {
    pub fn get(&self, id: u64) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == id)
    }
    pub fn get_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }
    pub fn current(&self) -> Option<&View> {
        self.get(self.active)?.page()
    }
    pub fn state(&self, running: bool) -> Value {
        let active = self.get(self.active);
        let url = active.map(|t| t.url.as_str()).unwrap_or_default();
        let nav = active.and_then(Tab::page);
        let (can_back, can_forward) = nav
            .map(|v| unsafe {
                (
                    flag(|p| v.web.CanGoBack(p)),
                    flag(|p| v.web.CanGoForward(p)),
                )
            })
            .unwrap_or_default();
        json!({"tabs":self.tabs.iter().map(Tab::as_json).collect::<Vec<_>>(),
            "activeTabId":self.active.to_string(),"canGoBack":can_back,"canGoForward":can_forward,
            "loading":active.is_some_and(|t|t.loading),"isSecure":url.starts_with("https://"),
            "displayUrl":if url=="about:blank"{""}else{url},"collectorOpen":self.sidebar,"agentRunning":running})
    }
    pub fn session(&self) -> Value {
        let mut at = 0;
        let mut tabs = vec![];
        for tab in &self.tabs {
            if !valid_address(&tab.url) {
                continue;
            }
            if tab.id == self.active {
                at = tabs.len();
            }
            tabs.push(json!({"url":tab.url,"title":tab.title}));
        }
        json!({"tabs":tabs,"activeIndex":at,"collectorOpen":self.sidebar})
    }
}

pub fn bind_page(view: &View, id: u64, origin: String) -> Result<()> {
    static HOME: LazyLock<String> = LazyLock::new(|| {
        format!(
            "data:text/html;charset=utf-8;base64,{}",
            STANDARD.encode(ui::html(Role::Page).as_bytes())
        )
    });
    platform::accelerators(view)?;
    unsafe {
        let web = &view.web;
        web.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |w, args| {
                if let (Some(web), Some(a)) = (w, args) {
                    let address = wide(|p| a.Uri(p));
                    let local = address.starts_with("data:") && address == *HOME;
                    let current = wide(|p| web.Source(p));
                    if !(local
                        || address == "about:blank"
                        || valid_address(&address)
                        || blob_allowed(&address, &current)
                        || (current.is_empty() || current == "about:blank")
                            && blob_allowed(&address, &origin))
                    {
                        a.SetCancel(true)?;
                        dispatch(move |app| app.blocked(id));
                        return Ok(());
                    }
                    let mut nav_id = 0;
                    a.NavigationId(&mut nav_id)?;
                    dispatch(move |app| {
                        app.navigating(id, nav_id, local || address == "about:blank")
                    });
                }
                Ok(())
            })),
            &mut 0,
        )?;
        if let Ok(extension) = web.cast::<ICoreWebView2_18>() {
            extension.add_LaunchingExternalUriScheme(
                &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
                    if let Some(a) = args {
                        a.SetCancel(true)?;
                    }
                    Ok(())
                })),
                &mut 0,
            )?;
        }
        web.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |sender, args| {
                if let (Some(w), Some(a)) = (sender, args) {
                    a.SetHandled(true)?;
                    let dest = wide(|p| a.Uri(p));
                    let from = wide(|p| w.Source(p));
                    if valid_address(&dest)
                        || dest == "about:blank"
                        || dest.is_empty()
                        || blob_allowed(&dest, &from)
                    {
                        let popup = Popup {
                            done: a.GetDeferral()?,
                            args: a,
                            opener: id,
                            activate: GetKeyState(VK_CONTROL.0 as i32) >= 0,
                        };
                        dispatch(move |app| app.open_tab(dest, None, Some(popup), true));
                    } else {
                        dispatch(move |app| app.blocked(id));
                    }
                }
                Ok(())
            })),
            &mut 0,
        )?;
        web.add_WindowCloseRequested(
            &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                dispatch(move |app| {
                    // WebView2 requests that an attachment popup close as
                    // soon as it hands the response to its download manager.
                    // Closing its controller now also removes StateChanged.
                    if app.files.busy(id)
                        && let Some(tab) = app.browser.get_mut(id)
                    {
                        tab.close_after_download = Some(tab.nav_id);
                    } else {
                        app.close_tab(id);
                    }
                });
                Ok(())
            })),
            &mut 0,
        )?;
        web.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                if let Some(a) = args {
                    let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                    a.PermissionKind(&mut kind)?;
                    if kind == COREWEBVIEW2_PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS {
                        dispatch(|app| {
                            app.notice(
                                "error",
                                "浏览器已阻止连续自动下载，请在网页中逐个点击附件。",
                            )
                        });
                    }
                    if kind != COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS
                        || !flag(|p| a.IsUserInitiated(p))
                    {
                        a.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                    }
                }
                Ok(())
            })),
            &mut 0,
        )?;
        web.add_SourceChanged(
            &SourceChangedEventHandler::create(Box::new(move |_, _| {
                dispatch(move |a| a.meta(id));
                Ok(())
            })),
            &mut 0,
        )?;
        web.add_HistoryChanged(
            &HistoryChangedEventHandler::create(Box::new(move |_, _| {
                dispatch(move |a| a.meta(id));
                Ok(())
            })),
            &mut 0,
        )?;
        web.add_DocumentTitleChanged(
            &DocumentTitleChangedEventHandler::create(Box::new(move |_, _| {
                dispatch(move |a| a.meta(id));
                Ok(())
            })),
            &mut 0,
        )?;
        web.cast::<ICoreWebView2_2>()?.add_DOMContentLoaded(
            &DOMContentLoadedEventHandler::create(Box::new(move |_, args| {
                if let Some(a) = args {
                    let mut nav = 0;
                    a.NavigationId(&mut nav)?;
                    dispatch(move |app| app.dom_ready(id, nav));
                }
                Ok(())
            })),
            &mut 0,
        )?;
        web.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                if let Some(a) = args {
                    let mut nav = 0;
                    a.NavigationId(&mut nav)?;
                    let ok = flag(|p| a.IsSuccess(p));
                    let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                    let _ = a.WebErrorStatus(&mut status);
                    dispatch(move |app| app.loaded(id, nav, ok, status));
                }
                Ok(())
            })),
            &mut 0,
        )?;
        web.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                if let Some(a) = args {
                    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                    a.ProcessFailedKind(&mut kind)?;
                    dispatch(move |app| app.crashed(id, kind));
                }
                Ok(())
            })),
            &mut 0,
        )?;
        if let Ok(icons) = web.cast::<ICoreWebView2_15>() {
            icons.add_FaviconChanged(
                &FaviconChangedEventHandler::create(Box::new(move |sender, _| {
                    let Some(web) = sender else { return Ok(()) };
                    let source = wide(|p| web.Source(p));
                    let _ = web.cast::<ICoreWebView2_15>()?.GetFavicon(
                        COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG,
                        &GetFaviconCompletedHandler::create(Box::new(move |hr, stm| {
                            let mut icon = String::new();
                            if let (Ok(()), Some(stream)) = (hr, stm) {
                                let mut buf = vec![0u8; 65536];
                                let mut got = 0;
                                if stream
                                    .Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut got))
                                    .is_ok()
                                    && got > 8
                                    && (got as usize) < buf.len()
                                    && buf.starts_with(b"\x89PNG\r\n\x1a\n")
                                {
                                    icon = format!(
                                        "data:image/png;base64,{}",
                                        STANDARD.encode(&buf[..got as usize])
                                    );
                                }
                            }
                            dispatch(move |app| {
                                if let Some(t) = app.browser.get_mut(id)
                                    && t.url == source
                                {
                                    t.favicon = icon;
                                    app.changed(false);
                                }
                            });
                            Ok(())
                        })),
                    );
                    Ok(())
                })),
                &mut 0,
            )?;
        }
    }
    Ok(())
}

impl App {
    pub fn restore_session(&mut self, session: &Value) {
        self.browser.sidebar = session["collectorOpen"].as_bool().unwrap_or(false);
        let mut entries = session["tabs"].as_array().cloned().unwrap_or_default();
        if entries.is_empty() {
            entries = self
                .browser
                .defaults
                .as_array()
                .cloned()
                .unwrap_or_default();
        }
        let index = session["activeIndex"].as_u64().unwrap_or(0) as usize;
        if entries.is_empty() {
            self.open_tab(String::new(), None, None, true);
        }
        for (i, entry) in entries.iter().take(30).enumerate() {
            let url = entry["url"]
                .as_str()
                .filter(|v| valid_address(v))
                .unwrap_or_default();
            let title = entry["title"]
                .as_str()
                .or(entry["label"].as_str())
                .map(str::to_owned);
            self.open_tab(url.into(), title, None, i == index || i == 0);
        }
        self.layout();
    }

    pub fn open_tab(
        &mut self,
        url: String,
        title: Option<String>,
        popup: Option<Popup>,
        activate: bool,
    ) {
        if self.browser.tabs.len() >= 64 {
            self.notice("error", "当前最多可打开 64 个标签页，请先关闭几个标签。");
            return;
        }
        let activate = popup.as_ref().map(|p| p.activate).unwrap_or(activate);
        let opener = popup.as_ref().map(|p| p.opener);
        let origin = opener
            .and_then(|id| self.browser.get(id))
            .map(|t| t.url.clone())
            .unwrap_or_default();
        let b = &mut self.browser;
        b.next_id += 1;
        let id = b.next_id;
        b.tabs.push(Tab {
            id,
            view: None,
            url: url.clone(),
            title: title.unwrap_or_else(|| {
                if url.is_empty() {
                    "新标签页".into()
                } else {
                    "加载中…".into()
                }
            }),
            favicon: String::new(),
            loading: true,
            ready: false,
            epoch: 0,
            waiting: vec![],
            capture: None,
            monitored_url: None,
            returning: false,
            document: None,
            opener,
            close_after_download: None,
            crash_count: 0,
            last_crash: None,
            retry: None,
            nav_id: 0,
            home_nav: false,
            prior: None,
        });
        if activate || b.active == 0 {
            b.active = id;
        }
        self.layout();
        self.changed(true);
        let r = View::begin(&self.env, self.hwnd(), Role::Page, move |v| {
            dispatch(move |app| {
                if app.browser.get(id).is_none() {
                    return;
                }
                let ready = (|| -> Result<()> {
                    let view = v?;
                    bind_page(&view, id, origin)?;
                    files::bind(&view, id, &app.downloads)?;
                    if let Some(popup) = popup {
                        unsafe {
                            popup.args.SetNewWindow(&view.web)?;
                            popup.args.SetHandled(true)?;
                        }
                        drop(popup);
                    } else if url.is_empty() {
                        view.show_html(&ui::html(Role::Page))?;
                    } else {
                        ensure!(valid_address(&url), "网址无效");
                        view.navigate(&url)?;
                    }
                    app.browser.get_mut(id).context("页面已关闭")?.view = Some(view);
                    // A restored website may be offline. Never hold the UI for its
                    // response. A fresh profile must actually load the bundled home.
                    if !url.is_empty() {
                        app.page_available();
                    }
                    app.layout();
                    Ok(())
                })();
                if let Err(e) = ready {
                    app.page_error(id, &e.to_string());
                }
            })
        });
        if let Err(e) = r {
            self.page_error(id, &e.to_string());
        }
    }

    fn page_error(&mut self, id: u64, error: &str) {
        if let Some(t) = self.browser.get_mut(id) {
            t.loading = false;
            t.title = "无法打开页面".into();
        }
        self.notice("error", &format!("无法创建标签页。{error}"));
        self.changed(false);
    }
    pub fn blocked(&mut self, id: u64) {
        if let Some(t) = self.browser.get_mut(id) {
            t.loading = false;
        }
        self.notice("error", "已阻止不支持的导航，请使用 HTTP 或 HTTPS 网址。");
        self.changed(false);
    }
    pub fn close_tab(&mut self, id: u64) {
        self.finish_capture(id, false);
        let b = &mut self.browser;
        let Some(pos) = b.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let tab = b.tabs.remove(pos);
        for (_, cmd) in tab.waiting {
            let _ = cmd.reply.send(Ok(Value::Null));
        }
        if b.tabs.is_empty() {
            self.open_tab(String::new(), None, None, true);
            return;
        }
        if b.active == id {
            b.active = b.tabs[pos.min(b.tabs.len() - 1)].id;
        }
        self.layout();
        self.changed(true);
    }
    pub fn activate(&mut self, id: u64) {
        if self.browser.get(id).is_some() {
            self.browser.active = id;
            self.layout();
            self.changed(true);
        }
    }
    pub fn layout(&self) {
        let hwnd = self.hwnd();
        if self.orb.visible || unsafe { IsIconic(hwnd).as_bool() } {
            for view in [&self.toolbar, &self.collector]
                .into_iter()
                .chain(self.browser.tabs.iter().filter_map(Tab::page))
            {
                let _ = view.present(false);
            }
            return;
        }
        let mut rect = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut rect) }.is_err() || rect.right == 0 || rect.bottom == 0
        {
            return;
        }
        let dpi = platform::scale(hwnd);
        let top = (88. * dpi).round() as i32;
        let side = ((500. * dpi) as i32).min((rect.right - (320. * dpi) as i32).max(0));
        let bar = RECT {
            bottom: top,
            ..rect
        };
        let panel = RECT {
            top,
            left: rect.right - side,
            ..rect
        };
        let body = RECT {
            top,
            right: if self.browser.sidebar {
                panel.left
            } else {
                rect.right
            },
            ..rect
        };
        let _ = self.toolbar.bounds(bar, true);
        let _ = self.collector.bounds(panel, self.browser.sidebar);
        for tab in &self.browser.tabs {
            if let Some(page) = tab.page() {
                let _ = page.bounds(body, tab.id == self.browser.active);
            }
        }
    }
    pub fn parent_moved(&self) {
        for v in [Some(&self.toolbar), Some(&self.collector)]
            .into_iter()
            .chain(self.browser.tabs.iter().map(Tab::page))
            .flatten()
        {
            unsafe {
                let _ = v.control.NotifyParentWindowPositionChanged();
            }
        }
    }
    pub fn meta(&mut self, id: u64) {
        let Some(tab) = self.browser.get_mut(id) else {
            return;
        };
        if let Some(view) = &tab.view {
            let url = view.source();
            // WebView2 sends history/title updates for its initial about:blank
            // while Navigate is still in flight. Do not erase a restored URL
            // or discard the user's selected sources during that interval.
            if tab.loading
                && !tab.ready
                && !tab.home_nav
                && valid_address(&tab.url)
                && (url.is_empty() || url == "about:blank" || url.starts_with("data:"))
            {
                return;
            }
            if tab.ready && tab.home_nav {
                // The URI exposed by Source can be empty on a history traversal
                // back to NavigateToString. Never leave a previous site's URL there.
                tab.url.clear();
            } else if !url.is_empty() {
                tab.url = if url == "about:blank" || url.starts_with("data:") {
                    String::new()
                } else {
                    url
                };
            }
            let title = view.title();
            tab.title = if tab.url.is_empty() && tab.opener.is_none() {
                "新标签页".into()
            } else if title.is_empty() {
                tab.url.chars().take(240).collect()
            } else {
                title.chars().take(240).collect()
            };
        }
        self.changed(true);
    }
    fn navigating(&mut self, id: u64, nav: u64, home: bool) {
        if self.browser.get(id).is_some_and(|t| t.nav_id != nav) {
            self.finish_capture(id, false);
        }
        if let Some(t) = self.browser.get_mut(id) {
            if t.ready && t.nav_id != nav && valid_address(&t.url) {
                t.prior = Some((
                    t.url.clone(),
                    std::mem::take(&mut t.favicon),
                    t.document.take(),
                ));
            }
            t.loading = true;
            t.ready = false;
            t.home_nav = home;
            t.document = None;
            t.favicon.clear();
            t.nav_id = nav;
            t.epoch += 1;
            // A new user navigation supersedes any pending automatic reload.
            t.retry = None;
        }
        self.changed(false);
    }
    fn dom_ready(&mut self, id: u64, nav: u64) {
        if let Some(t) = self.browser.get_mut(id)
            && t.nav_id == nav
        {
            t.ready = true;
            self.meta(id);
            self.resume_readers(id);
        }
    }
    fn loaded(&mut self, id: u64, nav: u64, ok: bool, status: COREWEBVIEW2_WEB_ERROR_STATUS) {
        if let Some(t) = self.browser.get_mut(id)
            && t.nav_id == nav
        {
            t.loading = false;
            t.ready = true;
            if ok {
                self.page_available();
            }
            self.meta(id);
            if let Some(t) = self.browser.get_mut(id) {
                let prior = t.prior.take();
                if !ok
                    && matches!(
                        status,
                        COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED
                            | COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED
                    )
                {
                    // WebView2 treats a navigation handed to the download
                    // manager as CONNECTION_ABORTED. The original document
                    // and its preview remain valid if its URL is unchanged.
                    if let Some((url, icon, document)) = prior
                        && t.url == url
                    {
                        t.favicon = icon;
                        t.document = document;
                    }
                } else if !ok {
                    t.title = "无法打开页面".into();
                }
                self.changed(false);
            }
            self.resume_readers(id);
            self.finish_capture(id, ok);
        }
    }
    fn crashed(&mut self, id: u64, kind: COREWEBVIEW2_PROCESS_FAILED_KIND) {
        if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
            self.finish_capture(id, false);
        }
        if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED {
            self.restart_after_browser_failure();
        } else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
            && let Some(t) = self.browser.get_mut(id)
        {
            if t.last_crash
                .is_none_or(|n| n.elapsed() > Duration::from_secs(60))
            {
                t.crash_count = 0;
            }
            t.last_crash = Some(Instant::now());
            t.crash_count = t.crash_count.saturating_add(1);
            t.ready = false;
            t.loading = false;
            t.document = None;
            t.epoch = t.epoch.saturating_add(1);
            if t.crash_count <= 3 {
                t.title = "页面崩溃，正在重新加载".into();
                t.retry = Some(Instant::now() + Duration::from_millis(600));
                self.timer(platform::RETRY_TIMER, 650);
            } else {
                t.title = "页面反复崩溃，请手动刷新".into();
            }
            self.changed(false);
        }
    }
    pub fn reload_after_crash(&mut self) {
        for tab in &mut self.browser.tabs {
            if tab.retry.take().is_some()
                && let Some(v) = tab.page()
            {
                unsafe {
                    let _ = v.web.Reload();
                }
            }
        }
    }
    pub fn browser_request(&mut self, cmd: &str, args: &[Value]) -> Result<()> {
        let arg = args.first().and_then(Value::as_str).unwrap_or_default();
        let b = &mut self.browser;
        let id = arg.parse::<u64>().unwrap_or(b.active);
        match cmd {
            "tabs:create" => {
                let address = if arg.is_empty() {
                    String::new()
                } else {
                    normalize(arg).context("不能打开这个网址")?
                };
                self.open_tab(address, None, None, true);
            }
            "tabs:activate" => self.activate(id),
            "tabs:close" => {
                if self.files.busy(id) {
                    if !self.confirm_action("这个标签页仍在下载文件。确认取消下载并关闭标签页吗？")
                    {
                        return Ok(());
                    }
                    self.files.cancel_tab(id);
                    self.notice("error", "下载已取消，未完成的文件不会保存。");
                }
                self.close_tab(id);
            }
            "tabs:next" | "tabs:previous" => {
                let n = b.tabs.len();
                if n > 0 {
                    let pos = b.tabs.iter().position(|t| t.id == b.active).unwrap_or(0);
                    let id = b.tabs[(pos + if cmd == "tabs:next" { 1 } else { n - 1 }) % n].id;
                    self.activate(id);
                }
            }
            "collector:toggle" | "collector:show" | "collector:close" => {
                b.sidebar = match cmd {
                    "collector:toggle" => !b.sidebar,
                    "collector:show" => true,
                    _ => false,
                };
                self.layout();
                self.changed(true);
            }
            "nav:address" => unsafe {
                self.toolbar
                    .control
                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)?;
                self.toolbar.eval("document.getElementById('url').focus();document.getElementById('url').select()", |_|{})?;
            },
            _ => {
                let t = b.get_mut(b.active).context("请先打开标签页")?;
                if matches!(
                    cmd,
                    "nav:force" | "tabs:navigate" | "nav:home" | "nav:reload"
                ) {
                    t.retry = None;
                    t.crash_count = 0;
                }
                let v = t.page().context("标签页正在创建，请稍后重试")?;
                unsafe {
                    match cmd {
                        "tabs:navigate" => {
                            v.navigate(&normalize(arg).context("请输入有效的网址或搜索关键词")?)?
                        }
                        "nav:home" => {
                            v.show_html(&ui::html(Role::Page))?;
                        }
                        "nav:back" if flag(|p| v.web.CanGoBack(p)) => v.web.GoBack()?,
                        "nav:forward" if flag(|p| v.web.CanGoForward(p)) => v.web.GoForward()?,
                        "nav:back" | "nav:forward" => {}
                        "nav:reload" if t.loading => v.web.Stop()?,
                        "nav:reload" => v.web.Reload()?,
                        "nav:force" => v.web.CallDevToolsProtocolMethod(
                            &HSTRING::from("Page.reload"),
                            &HSTRING::from(r#"{"ignoreCache":true}"#),
                            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                                |_, _| Ok(()),
                            )),
                        )?,
                        "nav:zoom-in" | "nav:zoom-out" | "nav:zoom-reset" => {
                            let mut factor = 1.;
                            v.control.ZoomFactor(&mut factor)?;
                            let zoom = match cmd {
                                "nav:zoom-in" => factor + 0.1,
                                "nav:zoom-out" => factor - 0.1,
                                _ => 1.,
                            };
                            v.control
                                .SetZoomFactor((zoom * 10.).round().clamp(5., 30.) / 10.)?;
                        }
                        "page:devtools" => v.web.OpenDevToolsWindow()?,
                        _ => anyhow::bail!("未知浏览器操作"),
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn navigation() {
        for (s, out) in [
            ("localhost:3030", "http://localhost:3030/"),
            ("192.168.0.1", "http://192.168.0.1/"),
            ("web.example/a", "https://web.example/a"),
            ("hello there", "https://www.bing.com/search?q=hello%20there"),
            ("localhost", "http://localhost/"),
        ] {
            assert_eq!(normalize(s).as_deref(), Some(out));
        }
        for val in [
            "",
            "javaScript:alert(1)",
            "file:///D:/",
            "data:text/html,test",
            "mailto:x",
            "ftp://host",
            "https://x:y@example.org",
            "blob:https://host/f",
        ] {
            assert!(normalize(val).is_none(), "{val}");
        }
        assert!(blob_allowed(
            "blob:https://a.test/abc",
            "https://a.test/path"
        ));
        assert!(!blob_allowed(
            "blob:https://b.test/abc",
            "https://a.test/path"
        ));
    }
}
