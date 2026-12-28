//! The renderer only observes its document. Results are untrusted and are capped
//! and checked again in the Rust collector before they can reach storage.
use crate::{
    app::{App, dispatch},
    browser::{normalize, same_page, valid_address},
    platform,
    ui::{self, Call},
};
use anyhow::{Context, Result};
use search_agent::{
    engine::{BrowserAction as Action, BrowserCommand},
    webview::View,
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};
use webview2_com::Microsoft::Web::WebView2::Win32::*;

const INSTALL: &str = include_str!("../src/probe/install.js");
const REFRESH: &str = include_str!("../src/probe/refresh.js");
const EXTRACT: &str = include_str!("../src/probe/extract.js");
const DRAIN: &str = r#"(() => {
  const p=window.__searchAgentLiveProbe;
  if (!p || p.version!==4 || typeof p.drain !== 'function') return null;
  const raw=p.drain();
  if(!Array.isArray(raw)) return [];
  return raw.slice(0,400).filter(i=>i && typeof i.text==='string' && i.text.length<=4000)
    .map(i=>({text:i.text,time:String(i.time||'').slice(0,96),ts:Number(i.ts)||0,seq:Number(i.seq)||0}));
})()"#;
const REMOVE: &str = r#"(()=>{const p=window.__searchAgentLiveProbe;try{p?.dispose?.()}finally{delete window.__searchAgentLiveProbe}})()"#;

type Reply = tokio::sync::oneshot::Sender<Result<Value, String>>;
struct Batch {
    tab: u64,
    epoch: u64,
    outstanding: usize,
    reply: Option<Reply>,
    entries: Vec<Value>,
    snapshot: Value,
    refreshed: Option<String>,
    refresh: bool,
    succeeded: bool,
}

type Shared = Rc<RefCell<Batch>>;
enum Part {
    Drain,
    Refresh,
    Snapshot,
}

fn finish(group: &Shared, kind: Part, mut value: Value) {
    let mut b = group.borrow_mut();
    match kind {
        Part::Snapshot => {
            if let Some(text) = value["text"].as_str() {
                value["excerpt"] = json!(text.chars().take(20000).collect::<String>());
            }
            b.snapshot = value;
        }
        Part::Refresh => {
            if let Some(label) = value.as_str().filter(|s| !s.is_empty() && s.len() < 200) {
                b.refreshed = Some(label.into());
            }
        }
        Part::Drain => {
            if let Some(entries) = value.as_array_mut() {
                b.succeeded = true;
                // Keep the overall reply bounded even if a page creates many frames.
                let capacity = 2000usize.saturating_sub(b.entries.len());
                b.entries.extend(entries.drain(..).take(capacity));
            }
        }
    }
    b.outstanding = b.outstanding.saturating_sub(1);
    if b.outstanding != 0 {
        return;
    }
    let Some(reply) = b.reply.take() else { return };
    let id = b.tab;
    let epoch = b.epoch;
    let answer = if b.refresh {
        Ok(json!(b.refreshed.take().unwrap_or_default()))
    } else if !b.succeeded && !b.snapshot.is_object() {
        Err("页面脚本暂不可用".into())
    } else {
        Ok(json!({"items":std::mem::take(&mut b.entries),"snapshot":b.snapshot.take()}))
    };
    dispatch(move |app| {
        let response = match app.browser.get(id) {
            Some(t)
                if t.epoch == epoch
                    && t.monitored_url
                        .as_deref()
                        .is_none_or(|url| same_page(&t.url, url)) =>
            {
                answer
            }
            Some(_) => Err("网页已重新导航".into()),
            None => Ok(Value::Null),
        };
        let _ = reply.send(response);
    });
}

fn read_frame(web: &ICoreWebView2, frame: Option<&ICoreWebView2Frame2>, batch: &Shared) {
    let group = batch.clone();
    let target = web.clone();
    let sub = frame.cloned();
    if View::execute(web, frame, DRAIN, move |value| {
        if value.is_array() || group.borrow().reply.as_ref().is_none_or(Reply::is_closed) {
            finish(&group, Part::Drain, value);
        } else {
            // New navigation or a newly attached frame. Install and drain in one invocation.
            let code = format!("(()=>{{{INSTALL};return {DRAIN}}})()");
            let g = group.clone();
            if View::execute(&target, sub.as_ref(), &code, move |v| {
                finish(&g, Part::Drain, v)
            })
            .is_err()
            {
                finish(&group, Part::Drain, Value::Null);
            }
        }
    })
    .is_err()
    {
        finish(batch, Part::Drain, Value::Null);
    }
}

fn query(view: &View, id: u64, epoch: u64, snapshot: bool, refresh: bool, reply: Reply) {
    let frames = view.frames();
    let group = Rc::new(RefCell::new(Batch {
        tab: id,
        epoch,
        outstanding: 1 + frames.len() + usize::from(snapshot),
        reply: Some(reply),
        entries: vec![],
        snapshot: Value::Null,
        refreshed: None,
        refresh,
        succeeded: false,
    }));
    if snapshot {
        let g = group.clone();
        let code =
            format!("(()=>{{const s={EXTRACT};s.title=document.title.slice(0,256);return s}})()");
        if view
            .eval(&code, move |v| finish(&g, Part::Snapshot, v))
            .is_err()
        {
            finish(&group, Part::Snapshot, Value::Null)
        }
    }
    for frame in std::iter::once(None).chain(frames.iter().map(Some)) {
        if refresh {
            let g = group.clone();
            if View::execute(&view.web, frame, REFRESH, move |v| {
                finish(&g, Part::Refresh, v)
            })
            .is_err()
            {
                finish(&group, Part::Refresh, Value::Null)
            }
        } else {
            read_frame(&view.web, frame, &group);
        }
    }
}

impl App {
    pub fn resume_readers(&mut self, id: u64) {
        let Some(t) = self.browser.get_mut(id) else {
            return;
        };
        for (_, cmd) in std::mem::take(&mut t.waiting) {
            self.page_command(cmd);
        }
    }
    pub fn expire_readers(&mut self) {
        let mut pending = false;
        let mut expired = vec![];
        for tab in &mut self.browser.tabs {
            if let Some((time, _, _)) = tab.capture {
                if time.elapsed() > Duration::from_secs(11) {
                    if let Some((_, _, call)) = tab.capture.take() {
                        expired.push(call);
                    }
                } else {
                    pending = true;
                }
            }
            for (time, cmd) in std::mem::take(&mut tab.waiting) {
                if cmd.reply.is_closed() {
                    continue;
                }
                if time.elapsed() > Duration::from_secs(11) {
                    let _ = cmd.reply.send(Err("页面加载超时".into()));
                } else {
                    tab.waiting.push((time, cmd));
                    pending = true;
                }
            }
        }
        for call in expired {
            self.result(call, Err("网页加载超时，请刷新后重新采集。".into()));
        }
        if !pending {
            self.cancel_timer(platform::STATUS_TIMER);
        }
    }
    pub fn page_command(&mut self, mut cmd: BrowserCommand) {
        if cmd.reply.is_closed() && !matches!(cmd.action, Action::Retire) {
            return;
        }
        let id = if cmd.id.is_empty() {
            self.browser.active
        } else {
            cmd.id.parse().unwrap_or_default()
        };
        let Some(t) = self.browser.get_mut(id) else {
            let _ = cmd.reply.send(Ok(Value::Null));
            return;
        };
        cmd.id = id.to_string();
        // A manually paused or redirected origin must never be scrolled or
        // refreshed by an outstanding command for a different document.
        if !matches!(
            cmd.action,
            Action::Retire | Action::Resolve | Action::Navigate(_)
        ) {
            if t.crash_count > 3 && !t.ready {
                let _ = cmd.reply.send(Ok(json!({"paused":true})));
                return;
            }
            if matches!(
                cmd.action,
                Action::Refresh | Action::ScrollTop | Action::Reload
            ) && t
                .monitored_url
                .as_ref()
                .is_some_and(|url| !same_page(&t.url, url))
            {
                let _ = cmd.reply.send(Err("页面已跳转，等待返回原来源".into()));
                return;
            }
        }
        let wait = |cmd: BrowserCommand, tab: &mut crate::browser::Tab| {
            if tab.waiting.len() < 10 {
                tab.waiting.push((Instant::now(), cmd));
            } else {
                let _ = cmd.reply.send(Err("标签页繁忙".into()));
            }
        };
        if (!t.ready || t.view.is_none()) && !matches!(cmd.action, Action::Retire | Action::Reload)
        {
            wait(cmd, t);
            self.timer(platform::STATUS_TIMER, 500);
            return;
        }
        let Some(v) = t.view.as_ref() else {
            let _ = cmd.reply.send(Err("页面暂不可用".into()));
            return;
        };
        match cmd.action {
            Action::Retire => {
                t.monitored_url = None;
                t.returning = false;
                let _ = v.eval(REMOVE, |_| {});
                for f in v.frames() {
                    let _ = View::execute(&v.web, Some(&f), REMOVE, |_| {});
                }
                let _ = cmd.reply.send(Ok(json!(true)));
            }
            Action::Resolve => {
                let _ = cmd
                    .reply
                    .send(Ok(json!({"id":cmd.id,"url":t.url,"title":t.title})));
            }
            Action::Navigate(ref text) => {
                if let Some(address) = normalize(text)
                    && v.navigate(&address).is_ok()
                {
                    t.ready = false;
                    cmd.action = Action::Resolve;
                    wait(cmd, t);
                    self.timer(platform::STATUS_TIMER, 500);
                } else {
                    let _ = cmd.reply.send(Err("网页地址无效或导航失败".into()));
                }
            }
            Action::Reload => {
                if unsafe { v.web.Reload() }.is_ok() {
                    t.ready = false;
                    cmd.action = Action::Resolve;
                    wait(cmd, t);
                    self.timer(platform::STATUS_TIMER, 500);
                } else {
                    let _ = cmd.reply.send(Err("刷新失败".into()));
                }
            }
            Action::ScrollTop => {
                let _ = v.eval("window.scrollTo(0,0)", move |_| {
                    let _ = cmd.reply.send(Ok(json!(true)));
                });
            }
            Action::Poll {
                snapshot,
                ref expected_url,
            } => {
                if !valid_address(expected_url) {
                    let _ = cmd.reply.send(Err("来源网址无效".into()));
                    return;
                }
                if t.monitored_url.as_ref() != Some(expected_url) {
                    t.monitored_url = Some(expected_url.clone());
                    t.returning = false;
                }
                if !same_page(&t.url, expected_url) || !same_page(&v.source(), expected_url) {
                    // Try once. The target may redirect to a sign-in or consent
                    // page: keep the original identity and let the user finish.
                    if t.returning {
                        let _ = cmd.reply.send(Ok(json!({"diverted":true})));
                        return;
                    }
                    t.returning = true;
                    if v.navigate(expected_url).is_ok() {
                        t.ready = false;
                        cmd.action = Action::Poll {
                            snapshot: true,
                            expected_url: expected_url.clone(),
                        };
                        wait(cmd, t);
                        self.timer(platform::STATUS_TIMER, 500);
                    } else {
                        let _ = cmd.reply.send(Err("无法返回采集页面".into()));
                    }
                } else if !valid_address(&t.url) {
                    let _ = cmd.reply.send(Err("等待网页就绪".into()));
                } else {
                    t.returning = false;
                    query(v, id, t.epoch, snapshot, false, cmd.reply);
                }
            }
            Action::Refresh => query(v, id, t.epoch, false, true, cmd.reply),
        }
    }
    pub fn snapshot(&mut self, call: Option<Call>) -> Result<()> {
        let id = self.browser.active;
        let tab = self.browser.get_mut(id).context("请先打开网页")?;
        if tab.loading || !tab.ready {
            anyhow::ensure!(tab.capture.is_none(), "正在等待网页加载，请稍候。");
            tab.capture = Some((Instant::now(), tab.nav_id, call));
            self.timer(platform::STATUS_TIMER, 500);
            return Ok(());
        }
        self.read_snapshot(id, call)
    }
    pub fn finish_capture(&mut self, id: u64, ok: bool) {
        let Some(t) = self.browser.get_mut(id) else {
            return;
        };
        let Some((_, nav, call)) = t.capture.take() else {
            return;
        };
        if !ok || nav != t.nav_id {
            self.result(call, Err("网页加载中断、关闭或跳转，请重新采集。".into()));
        } else if let Err(e) = self.read_snapshot(id, call) {
            self.result(call, Err(e.to_string()));
        }
    }
    fn read_snapshot(&mut self, id: u64, call: Option<Call>) -> Result<()> {
        let tab = self.browser.get(id).context("请先打开网页")?;
        anyhow::ensure!(valid_address(&tab.url), "请先打开普通网页");
        let epoch = tab.epoch;
        let url = tab.url.clone();
        let page = tab.page().context("网页尚未就绪")?;
        page.eval(EXTRACT, move |mut snap| {
            dispatch(move |app| {
                let Some(tab) = app
                    .browser
                    .get(id)
                    .filter(|t| t.epoch == epoch && t.ready && t.url == url)
                else {
                    app.result(call, Err("网页已关闭或跳转，请重新采集".into()));
                    return;
                };
                let Some(text) = snap["text"].as_str() else {
                    app.result(call, Err("当前页面无法读取正文".into()));
                    return;
                };
                let length = text.encode_utf16().count();
                let excerpt = text.chars().take(6000).collect::<String>();
                snap["tabId"] = json!(id.to_string());
                snap["url"] = json!(tab.url);
                snap["title"] = json!(tab.title);
                snap["collectedAt"] = json!(chrono::Local::now().timestamp_millis());
                snap["excerpt"] = json!(excerpt);
                snap["textLength"] = json!(length);
                app.browser.sidebar = true;
                app.layout();
                app.changed(true);
                ui::event(&app.collector, "page:collected", &snap);
                app.result(call, Ok(json!({"ok":true})));
            })
        })
    }
}
