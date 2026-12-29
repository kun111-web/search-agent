//! Single-owner STA. Neither an HWND callback nor a WebView2 callback ever borrows
//! application state directly. Workers send data and all UI work runs between messages.
use crate::{
    Mode, Profile,
    browser::BrowserState,
    files::Downloads,
    ipc::{self, Op},
    orb::Orb,
    platform::{self, Window},
    ui,
};
use anyhow::{Context, Result, ensure};
use search_agent::{
    engine::Engine,
    storage::Store,
    webview::{self, Role, View},
};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment;
use windows::{
    Win32::{Foundation::*, UI::WindowsAndMessaging::*},
    core::w,
};

type Local = Box<dyn FnOnce(&mut App)>;
type Sendable = Box<dyn FnOnce(&mut App) + Send>;
// Two local NavigationCompleted events, two JS handshakes, one working browser.
const READY: u8 = 1 | 2 | 4 | 8 | 16;
thread_local! {
    static EVENTS:RefCell<VecDeque<Local>>=const{RefCell::new(VecDeque::new())};
    static TARGET:Cell<HWND>=const{Cell::new(HWND(std::ptr::null_mut()))};
}

fn wake(hwnd: HWND) {
    if !hwnd.0.is_null() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), platform::WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn dispatch(task: impl FnOnce(&mut App) + 'static) {
    let first = EVENTS.with_borrow_mut(|q| {
        q.push_back(Box::new(task));
        q.len() == 1
    });
    if first {
        wake(TARGET.get());
    }
}

#[derive(Clone)]
pub struct Proxy {
    tx: mpsc::Sender<Sendable>,
    target: usize,
}

impl Proxy {
    pub fn post(&self, task: impl FnOnce(&mut App) + Send + 'static) {
        if self.tx.send(Box::new(task)).is_ok() {
            wake(HWND(self.target as _));
        }
    }
}

pub struct App {
    pub browser: BrowserState,
    pub toolbar: View,
    pub collector: View,
    pub orb: Orb,
    pub files: Downloads,
    pub env: ICoreWebView2Environment,
    pub store: Store,
    pub downloads: PathBuf,
    #[cfg(feature = "desktop-qa")]
    pub proxy: Proxy,
    pub pending_update: Option<search_agent::updates::Package>,
    pub updates: search_agent::updates::Updater,
    pub jobs: mpsc::Sender<Op>,
    pub migration: Value,
    pub announce: bool,
    pub restoring: bool,
    pub closing: bool,
    pub restart: Option<bool>,
    pub isolated: bool,
    mode: Mode,
    fatal: Option<String>,
    ready: u8,
    dirty: bool,
    panel_events: Vec<Value>,
    exited: bool,
    recovered: bool,
    started: Instant,
    #[cfg(feature = "desktop-qa")]
    pub qa: crate::qa::QA,
    pub float: Window,
    main: Window,
}

impl App {
    pub fn can_show_windows(&self) -> bool {
        #[cfg(feature = "desktop-qa")]
        if self.mode == Mode::QA {
            return crate::qa::station::active() || crate::qa::station::off_input();
        }
        !self.isolated
    }
    pub fn hwnd(&self) -> HWND {
        self.main.0
    }
    pub fn timer(&self, n: usize, ms: u32) {
        unsafe {
            SetTimer(Some(self.hwnd()), n, ms, None);
        }
    }
    pub fn cancel_timer(&self, n: usize) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), n);
        }
    }
    pub fn changed(&mut self, save: bool) {
        self.dirty = true;
        if save && !self.closing && !self.restoring {
            self.timer(platform::SESSION_TIMER, 800);
        }
    }
    pub fn state(&self) -> Value {
        self.browser.state(self.orb.running())
    }
    pub fn notice(&mut self, state: &str, message: &str) {
        let payload = json!({"state":state,"message":message});
        #[cfg(feature = "desktop-qa")]
        self.qa.notice(&payload);
        ui::event(&self.toolbar, "files:event", &payload);
    }
    fn broadcast(&mut self) {
        if self.dirty {
            self.dirty = false;
            let state = self.state();
            ui::event(&self.toolbar, "browser:state", &state);
            ui::event(&self.collector, "browser:state", &state);
        }
    }
    pub fn page_available(&mut self) {
        self.signal(16);
    }
    fn signal(&mut self, bit: u8) {
        if self.ready == READY || self.closing {
            return;
        }
        self.ready |= bit;
        if self.ready != READY {
            return;
        }
        self.cancel_timer(platform::START_TIMER);
        self.changed(false);
        self.layout();
        if self.announce {
            ui::event(&self.collector, "data:migration", &self.migration);
        }
        // Only the first transition to READY is an application launch.
        if !matches!(self.mode, Mode::Smoke | Mode::WaitClose) {
            ui::event(&self.collector, "updates:startup", &true);
        }
        match self.mode {
            Mode::Desktop => platform::visible(self.hwnd(), true, true),
            Mode::Smoke => self.quit(),
            Mode::WaitClose => {
                unsafe {
                    let _ = SetPropW(
                        self.hwnd(),
                        w!("SearchAgent.Ready"),
                        Some(HANDLE(1usize as _)),
                    );
                }
                self.timer(platform::START_TIMER, 90_000);
            }
            #[cfg(feature = "desktop-qa")]
            Mode::QA => {
                if self.can_show_windows() {
                    platform::visible(self.hwnd(), true, false);
                }
                crate::qa::connect(self);
            }
        }
    }
    pub fn handshake(&mut self, role: Role) {
        self.signal(match role {
            Role::Toolbar => 4,
            Role::Collector => 8,
            _ => 0,
        });
    }
    pub fn panel_ready(&mut self, role: Role, ok: bool) {
        if role == Role::Orb {
            self.orb_ready(ok);
            return;
        }
        if !ok {
            self.fail("本地界面无法加载，请检查 WebView2 Runtime。");
            return;
        }
        self.signal(match role {
            Role::Toolbar => 1,
            Role::Collector => 2,
            _ => 0,
        });
    }
    pub fn agent_event(&mut self, event: Value) {
        let before = self.orb.running();
        self.orb.receive(&event);
        // Only the running indicator is exposed to the browser toolbar.
        // Detailed status remains an independent stream in the side panel.
        if self.orb.running() != before {
            self.changed(false);
        }
        #[cfg(feature = "desktop-qa")]
        self.qa.event(&event);
        // A poll can emit step, preview, queue, status and several filtering
        // events in succession. Preserve order, but pay for one WebView IPC
        // and layout pass. Never postpone the original timer for a new event.
        self.panel_events.push(event);
        match self.panel_events.len() {
            1 => {
                if unsafe { SetTimer(Some(self.hwnd()), platform::PANEL_TIMER, 55, None) } == 0 {
                    self.flush_panels();
                }
            }
            32.. => self.flush_panels(),
            _ => {}
        }
    }
    pub fn flush_panels(&mut self) {
        if !self.panel_events.is_empty() {
            self.cancel_timer(platform::PANEL_TIMER);
            ui::event(&self.collector, "agent:events", &self.panel_events);
            self.panel_events.clear();
            self.orb.flush();
        }
    }
    pub fn display_change(&mut self) {
        self.layout();
        if self.orb.visible {
            self.position_orb();
        }
    }
    pub fn on_timer(&mut self, id: usize) {
        if self.closing {
            return;
        }
        match id {
            platform::SESSION_TIMER => {
                self.cancel_timer(id);
                self.persist();
            }
            platform::ORB_TIMER => self.orb_tick(),
            platform::PANEL_TIMER => self.flush_panels(),
            platform::STATUS_TIMER => self.expire_readers(),
            platform::RETRY_TIMER => {
                self.cancel_timer(id);
                self.reload_after_crash();
            }
            platform::START_TIMER => {
                self.cancel_timer(id);
                if self.ready != READY {
                    self.fail(
                        "无法载入工具栏、采集助手或首个标签页，请修复 WebView2 Runtime 后重试。",
                    );
                } else {
                    self.quit();
                }
            }
            _ => {}
        }
    }
    pub fn persist(&self) {
        if !self.restoring && self.ready == READY {
            let _ = self
                .jobs
                .send(Op::Persist(self.browser.session(), self.orb.preferences()));
        }
    }
    pub fn restart_after_browser_failure(&mut self) {
        if self.closing {
            return;
        }
        if self.recovered && self.started.elapsed() < Duration::from_secs(60) || self.isolated {
            self.fail("浏览器进程异常退出，请检查系统的 WebView2 Runtime 并重新启动。");
        } else {
            self.restart = Some(true);
            self.quit();
        }
    }
    fn fail(&mut self, message: &str) {
        self.fatal = Some(message.to_string());
        self.quit();
    }
    pub fn quit(&mut self) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.files.shutdown();
        #[cfg(test)]
        debug_assert!(self.files.idle());
        self.persist();
        if self.jobs.send(Op::Quit).is_err() {
            self.stopped(Err("本地写入服务已停止".into()));
        }
    }
    pub fn stopped(&mut self, result: Result<(), String>) {
        if let Err(e) = result {
            self.fatal = Some(format!("保存数据失败。{e}"));
        }
        self.exited = true;
    }
    fn pump(&mut self, rx: mpsc::Receiver<Sendable>) -> Result<Option<bool>> {
        self.timer(platform::START_TIMER, 30_000);
        loop {
            // Limit one turn so heavy status traffic cannot starve native events.
            for _ in 0..128 {
                let Some(next) = EVENTS.with_borrow_mut(|q| q.pop_front()) else {
                    break;
                };
                next(self);
            }
            for call in rx.try_iter().take(128) {
                call(self);
            }
            if self.exited {
                break;
            }
            self.broadcast();
            if EVENTS.with_borrow(|q| !q.is_empty()) {
                wake(self.hwnd());
            }
            unsafe {
                let mut msg = MSG::default();
                let r = GetMessageW(&mut msg, None, 0, 0);
                ensure!(r.0 != -1, "Windows 消息循环中断");
                if !r.as_bool() {
                    self.quit();
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if let Some(e) = self.fatal.take() {
            anyhow::bail!(e)
        }
        Ok(self.restart)
    }
}

struct Startup {
    migration: Value,
    session: Value,
    settings: Value,
    panel: Value,
    announce: bool,
}
fn load(store: &Store) -> Result<Startup, String> {
    let migration = store.migrate()?;
    let announce = migration["legacy"] == true && !store.acknowledged(&migration);
    Ok(Startup {
        migration,
        session: store.read_session()?,
        settings: store.public_settings()?,
        panel: store.read_panel()?,
        announce,
    })
}

#[derive(Debug)]
pub struct WebViewStart(&'static str);
impl std::fmt::Display for WebViewStart {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

pub fn run(profile: Profile, recovered: bool) -> Result<Option<bool>> {
    let Profile {
        store,
        web,
        downloads,
        mode,
    } = profile;
    let isolated = mode != Mode::Desktop;
    let Some(_guard) = platform::lock(store.root(), isolated)? else {
        ensure!(!isolated, "当前测试资料正在使用中");
        return Ok(None);
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(3)
        .enable_all()
        .build()?;
    let _enter = runtime.enter();
    let _apartment = webview::Apartment::enter()?;
    let (main, float) = platform::windows(isolated)?;
    TARGET.set(main.0);
    let (tx_start, rx_start) = mpsc::channel();
    let temp = store.clone();
    let init = std::thread::spawn(move || {
        let _ = tx_start.send(load(&temp));
    });
    let env = webview::environment(&web).context(WebViewStart("创建 WebView2 环境失败"))?;
    let toolbar =
        View::open(&env, main.0, Role::Toolbar).context(WebViewStart("加载工具栏失败"))?;
    let collector =
        View::open(&env, main.0, Role::Collector).context(WebViewStart("加载采集助手失败"))?;
    let mut pid = 0;
    unsafe {
        toolbar.web.BrowserProcessId(&mut pid)?;
    }
    let startup = webview::pump_until(Duration::from_secs(600), || rx_start.try_recv().ok())?
        .map_err(anyhow::Error::msg)
        .context("历史数据检查失败，原文件已保留")?;
    init.join()
        .map_err(|_| anyhow::anyhow!("读取历史数据中断"))?;
    let (tx, rx) = mpsc::channel();
    let proxy = Proxy {
        tx,
        target: main.0.0 as usize,
    };
    let updates = proxy.clone();
    let requests = proxy.clone();
    let engine = Engine::spawn(
        store.clone(),
        move |e| updates.post(move |a| a.agent_event(e)),
        move |cmd| requests.post(move |a| a.page_command(cmd)),
    );
    let updates = search_agent::updates::Updater::default();
    let (jobs, worker) = ipc::start_worker(store.clone(), engine, proxy.clone(), updates.clone());
    let mut app = App {
        browser: BrowserState::default(),
        toolbar,
        collector,
        orb: Orb::new(&startup.panel),
        files: Downloads::default(),
        env,
        store,
        downloads,
        #[cfg(feature = "desktop-qa")]
        proxy,
        jobs,
        updates,
        pending_update: None,
        migration: startup.migration,
        announce: startup.announce,
        restoring: false,
        closing: false,
        restart: None,
        isolated,
        mode,
        fatal: None,
        ready: 0,
        dirty: false,
        panel_events: Vec::new(),
        exited: false,
        recovered,
        started: Instant::now(),
        #[cfg(feature = "desktop-qa")]
        qa: crate::qa::QA::default(),
        float,
        main,
    };
    app.browser.defaults = startup.settings["defaultSites"].clone();
    ui::bind(&app.toolbar)?;
    ui::bind(&app.collector)?;
    app.restore_session(&startup.session);
    if app.announce {
        app.browser.sidebar = true;
    }
    app.layout();
    let outcome = app.pump(rx);
    let pending = app.pending_update.take();
    let store = app.store.clone();
    TARGET.set(HWND::default());
    drop(app);
    EVENTS.with_borrow_mut(VecDeque::clear);
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("本地写入服务异常退出"))?;
    webview::wait_browser_exit(pid);
    if let Some(package) = pending {
        outcome?;
        ensure!(!isolated, "隔离模式不能更新程序");
        crate::update_windows::install(package, &store, Some(_guard)).context("更新未完成")?;
        return Ok(None);
    }
    outcome
}
