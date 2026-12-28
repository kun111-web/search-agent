//! Two independently paced page readers. Only the actor assigns arrival numbers, persists
//! items and sends UI events. Dropping a Run drops both pending browser replies and its inbox.
use super::{BrowserAction as Action, BrowserCommand, Job, queue::Item};
use crate::storage::dedup::{SeenKeys, item_key, strip_tail_section};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::{
    cmp::Reverse,
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, sleep, timeout},
};
use url::Url;

#[derive(Clone)]
pub(super) struct Browser(pub Arc<dyn Fn(BrowserCommand) + Send + Sync>);

impl Browser {
    async fn call(&self, id: &str, action: Action) -> Result<Value, String> {
        let (reply, rx) = oneshot::channel();
        (self.0)(BrowserCommand {
            id: id.into(),
            action,
            reply,
        });
        timeout(Duration::from_secs(15), rx)
            .await
            .map_err(|_| "网页响应超时")?
            .map_err(|_| "页面请求已失效")?
    }
    pub fn retire(&self, id: &str) {
        let (reply, _rx) = oneshot::channel();
        (self.0)(BrowserCommand {
            id: id.into(),
            action: Action::Retire,
            reply,
        });
    }
}

#[derive(Clone, Serialize)]
pub(super) struct Source {
    pub id: String,
    pub label: String,
    pub url: String,
    pub total: usize,
    pub dead: bool,
}

pub(super) enum Event {
    Start(Vec<Source>),
    Fresh {
        slot: usize,
        items: Vec<Item>,
        round: u64,
        start: Instant,
    },
    Step(&'static str, String, String),
    Status(String),
    Closed(usize),
    End(Result<String, String>),
}

pub(super) struct Run {
    events: mpsc::Receiver<Event>,
    task: Job<()>,
}

impl Run {
    pub fn start(browser: Browser, args: &Value, settings: &Value) -> Self {
        let (tx, events) = mpsc::channel(16);
        let mut ids = Vec::new();
        for value in args[1].as_array().into_iter().flatten() {
            let id = match value {
                Value::String(s) if !s.is_empty() => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => continue,
            };
            if !ids.contains(&id) {
                ids.push(id);
            }
            if ids.len() == 2 {
                break;
            }
        }
        let task = args[0].as_str().unwrap_or_default().trim().to_string();
        let refresh = Duration::from_secs_f64(
            settings["refreshSeconds"]
                .as_f64()
                .unwrap_or(45.)
                .clamp(0., 3600.),
        );
        let minutes = settings["maxMinutes"]
            .as_f64()
            .unwrap_or_default()
            .clamp(0., 1440.);
        let task = Box::pin(async move {
            let result = collect(browser, &tx, task, ids, refresh, minutes).await;
            let _ = tx.send(Event::End(result)).await;
        });
        Self { events, task }
    }
    pub async fn next(run: &mut Option<Run>) -> Event {
        let Some(run) = run else {
            return std::future::pending().await;
        };
        let event = tokio::select! {
            biased;
            event=run.events.recv()=>event,
            _=&mut run.task=>run.events.recv().await,
        };
        event.unwrap_or_else(|| Event::End(Err("采集任务意外中止".into())))
    }
}

pub fn is_url(task: &str) -> bool {
    static URL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:[a-z][a-z0-9+.-]*:|localhost(?::[0-9]+)?(?:/|$)|[a-z0-9_-]+(?:\.[a-z0-9_-]+)+(?:[/:?#]|$))").unwrap()
    });
    URL.is_match(task)
}

fn limited(text: &str, max: usize) -> String {
    let mut units = 0;
    text.chars()
        .take_while(|ch| {
            units += ch.len_utf16();
            units <= max
        })
        .collect()
}

async fn resolve(browser: &Browser, id: Option<&str>) -> Option<Source> {
    let v = browser.call(id?, Action::Resolve).await.ok()?;
    let url = v["url"].as_str()?;
    let parsed = Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let id = match &v["id"] {
        Value::String(s) if !s.is_empty() => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let head = v["title"]
        .as_str()
        .unwrap_or_default()
        .split(['-', '|', '｜', '_', '—', '–', '·'])
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let label = if head.encode_utf16().count() >= 2 {
        limited(&head, 16)
    } else {
        parsed.host_str()?.trim_start_matches("www.").into()
    };
    Some(Source {
        id,
        label,
        url: url.into(),
        total: 0,
        dead: false,
    })
}

async fn collect(
    browser: Browser,
    tx: &mpsc::Sender<Event>,
    task: String,
    ids: Vec<String>,
    refresh: Duration,
    minutes: f64,
) -> Result<String, String> {
    if is_url(&task) {
        browser
            .call("", Action::Navigate(task))
            .await
            .map_err(|_| "无法打开指定网页")?;
    }
    let (first, second) = tokio::join!(
        resolve(
            &browser,
            Some(ids.first().map(String::as_str).unwrap_or(""))
        ),
        resolve(&browser, ids.get(1).map(String::as_str))
    );
    let sources: Vec<_> = [first, second].into_iter().flatten().collect();
    if sources.is_empty() {
        return Err("请先打开一个网页，再开始采集。".into());
    }
    let _ = tx.send(Event::Start(sources.clone())).await;
    if sources.len() != ids.len() && !ids.is_empty() {
        let _ = tx
            .send(Event::Step(
                "collect",
                "来源".into(),
                "部分页面未就绪或已关闭，继续采集可用页面".into(),
            ))
            .await;
    }
    let monitor = |slot: usize| {
        let source = sources.get(slot);
        let browser = &browser;
        async move {
            if let Some(source) = source {
                Monitor::new(slot, source, browser, tx, refresh).run().await;
            }
        }
    };
    let readers = async {
        tokio::join!(monitor(0), monitor(1));
    };
    if minutes > 0. {
        if timeout(Duration::from_secs_f64(minutes * 60.), readers)
            .await
            .is_err()
        {
            return Ok(format!("已采集满 {minutes} 分钟，自动结束。"));
        }
    } else {
        readers.await;
    }
    Ok("要采的页面都关掉了，采集结束。".into())
}

struct Monitor<'a> {
    slot: usize,
    source: &'a Source,
    browser: &'a Browser,
    tx: &'a mpsc::Sender<Event>,
    seen: SeenKeys,
    refresh: Duration,
    fresh: Instant,
    snapshot: Option<Instant>,
    refreshed: Option<Instant>,
    live: bool,
    probe_found: bool,
}

impl<'a> Monitor<'a> {
    fn new(
        slot: usize,
        source: &'a Source,
        browser: &'a Browser,
        tx: &'a mpsc::Sender<Event>,
        refresh: Duration,
    ) -> Self {
        Self {
            slot,
            source,
            browser,
            tx,
            seen: SeenKeys::new(5000),
            refresh,
            fresh: Instant::now(),
            snapshot: None,
            refreshed: None,
            live: false,
            probe_found: false,
        }
    }
    async fn tell(&self, event: Event) {
        let _ = self.tx.send(event).await;
    }
    async fn step(&self, action: &'static str, message: &str) {
        self.tell(Event::Step(
            action,
            self.source.label.clone(),
            message.into(),
        ))
        .await;
    }
    async fn command(&self, action: Action) -> Result<Value, String> {
        self.browser.call(&self.source.id, action).await
    }
    async fn reload(&mut self) {
        if self.command(Action::Reload).await.is_err() {
            self.step("collect", "重新加载失败，稍后重试").await;
            return;
        }
        let _ = self.command(Action::ScrollTop).await;
        self.snapshot = None;
        self.probe_found = false;
        self.fresh = Instant::now();
        self.refreshed = Some(self.fresh);
    }
    async fn maybe_refresh(&mut self) {
        if self.refresh.is_zero()
            || self.fresh.elapsed() < self.refresh * if self.live { 3 } else { 1 }
            || self
                .refreshed
                .is_some_and(|t| t.elapsed() < Duration::from_secs(15))
        {
            return;
        }
        let clicked = self.command(Action::Refresh).await.unwrap_or_default();
        if let Some(name) = clicked.as_str().filter(|s| !s.is_empty()) {
            self.step(
                "refresh",
                &format!("没有新内容，点了页面上的“{}”", limited(name, 40)),
            )
            .await;
            sleep(Duration::from_millis(800)).await;
            self.fresh = Instant::now();
            self.refreshed = Some(self.fresh);
            self.snapshot = None;
        } else {
            self.step("refresh", "没有新内容，尝试重新加载页面").await;
            self.reload().await;
        }
    }

    async fn run(mut self) {
        let _ = self.command(Action::ScrollTop).await;
        let mut interval = 1200;
        let mut failed = 0u64;
        let mut paused = false;
        let mut heartbeat = Instant::now();
        let mut blocked = false;
        let mut latest = (0, String::new());
        for round in 1.. {
            let start = Instant::now();
            let snapshot = self
                .snapshot
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(15));
            let reply = self
                .command(Action::Poll {
                    snapshot,
                    expected_url: self.source.url.clone(),
                })
                .await;
            let mut gained = false;
            match reply {
                Ok(Value::Null) => {
                    self.tell(Event::Closed(self.slot)).await;
                    return;
                }
                Ok(data) if data["paused"] == true || data["diverted"] == true => {
                    if !paused {
                        let reason = if data["paused"] == true {
                            "页面反复崩溃，请手动刷新后继续"
                        } else {
                            "页面跳转到其他地址，已暂停读取。请在原标签完成登录或返回原页面"
                        };
                        self.step("collect", reason).await;
                        self.tell(Event::Status(format!("{} · {reason}", self.source.label)))
                            .await;
                    }
                    paused = true;
                    failed = 0;
                    self.snapshot = None;
                }
                Ok(data) if data["items"].is_array() => {
                    if failed > 0 || paused {
                        self.step("collect", "已恢复采集").await;
                        paused = false;
                        failed = 0;
                    }
                    let mut items = valid_items(&data);
                    self.probe_found |= !items.is_empty();
                    if !items.is_empty() {
                        blocked = false;
                    }
                    if snapshot {
                        blocked = items.is_empty() && blocked_page(&data["snapshot"]);
                        if blocked {
                            self.step("collect", "当前是验证页，继续等待").await;
                        } else if !self.probe_found && round > 1 {
                            items = split_blocks(&data["snapshot"]);
                        }
                        self.snapshot = Some(Instant::now());
                    }
                    let items = self.fresh_items(items);
                    if let Some(first) = items.first() {
                        if first.ts > latest.0 {
                            latest = (first.ts, first.time.clone());
                        }
                        self.live |= round > 1;
                        self.fresh = Instant::now();
                        gained = true;
                        self.tell(Event::Fresh {
                            slot: self.slot,
                            items,
                            round,
                            start,
                        })
                        .await;
                    } else if !blocked {
                        self.maybe_refresh().await;
                    }
                }
                _ => {
                    failed += 1;
                    if failed.is_multiple_of(3) {
                        self.step(
                            "collect",
                            &format!("连续 {failed} 轮采集失败，重新加载页面"),
                        )
                        .await;
                        self.reload().await;
                    } else if failed == 1 {
                        self.step("collect", "本轮读取网页失败，下一轮重试").await;
                    }
                }
            }
            if !paused && !gained && interval == 1200 {
                self.tell(Event::Status("采集中，等待页面更新".into()))
                    .await;
            }
            if !gained && heartbeat.elapsed() >= Duration::from_secs(30) {
                self.step(
                    "collect",
                    &format!(
                        "{} 秒无新增，最新仍是 {}",
                        self.fresh.elapsed().as_secs(),
                        if latest.1.is_empty() {
                            "未知"
                        } else {
                            &latest.1
                        }
                    ),
                )
                .await;
                heartbeat = Instant::now();
            }
            interval = if gained {
                1200
            } else {
                (interval + 400).min(4000)
            };
            sleep(Duration::from_millis(interval)).await;
        }
    }
    fn fresh_items(&mut self, items: Vec<Probe>) -> Vec<Item> {
        let mut fresh = Vec::new();
        for item in items {
            let text = strip_tail_section(&item.text);
            let key = item_key(&text);
            if key.is_empty() || self.seen.has(&key) {
                continue;
            }
            self.seen.add(key.clone());
            fresh.push(Item {
                text,
                key,
                time: item.time,
                ts: item.ts,
                arrival: item.seq,
                origin: self.source.label.clone(),
                origin_id: self.source.id.clone(),
                origin_url: self.source.url.clone(),
            });
        }
        fresh.sort_by_key(|i| Reverse((i.ts, i.arrival)));
        fresh
    }
}

#[derive(Default)]
struct Probe {
    text: String,
    time: String,
    ts: u64,
    seq: u64,
}

// ExecuteScript can serialize an integral JS Date as e.g. 1798429629000.0.
// Accept only exact non-negative integers in the JS Date range, in either encoding.
fn probe_number(value: &Value) -> u64 {
    value
        .as_f64()
        .filter(|v| (0.0..=8_640_000_000_000_000.0).contains(v) && v.fract() == 0.)
        .map_or(0, |v| v as u64)
}

fn valid_items(data: &Value) -> Vec<Probe> {
    // Untrusted frame replies. A normal frame drains at most 400 cards of <=3600 characters.
    data["items"]
        .as_array()
        .into_iter()
        .flatten()
        .take(3200)
        .filter_map(|i| {
            let text = i["text"].as_str()?.trim();
            if text.is_empty() || text.len() > 64 * 1024 {
                return None;
            }
            Some(Probe {
                text: text.into(),
                time: limited(i["time"].as_str().unwrap_or_default(), 80),
                ts: probe_number(&i["ts"]),
                seq: probe_number(&i["seq"]),
            })
        })
        .collect()
}

fn blocked_page(snapshot: &Value) -> bool {
    static BLOCKED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("(?i)安全验证|请进行验证|滑动验证|人机验证|访问验证|security verification|unusual traffic|captcha").unwrap()
    });
    ["title", "excerpt"]
        .iter()
        .any(|k| BLOCKED.is_match(&limited(snapshot[k].as_str().unwrap_or_default(), 500)))
}
fn split_blocks(snapshot: &Value) -> Vec<Probe> {
    static END: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"[。！？…；.!?;][")）'”’]*$"#).unwrap());
    static START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{1,2}:[0-9]{2}").unwrap());
    let text = snapshot["text"]
        .as_str()
        .filter(|t| !t.is_empty())
        .or_else(|| snapshot["excerpt"].as_str())
        .unwrap_or_default();
    let mut blocks: Vec<String> = Vec::new();
    // The excerpt is for previews. Extract.js already bounds the body at
    // 1,200,000 UTF-16 units. A single long article must keep its tail.
    for raw in text.lines() {
        let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            continue;
        }
        if let Some(prev) = blocks.last_mut()
            && (40..500).contains(&prev.encode_utf16().count())
            && !END.is_match(prev)
            && !START.is_match(&line)
        {
            prev.push_str(&line);
        } else {
            blocks.push(line);
        }
    }
    blocks.retain(|s| s.encode_utf16().count() >= 10);
    if (1..=12).contains(&blocks.len()) {
        blocks = vec![blocks.join("\n")];
    }
    blocks
        .into_iter()
        .take(60)
        .map(|text| Probe {
            text,
            ..Probe::default()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn webview_date_roundtrip_and_invalid_numbers() {
        for ts in [json!(1798429629000_u64), json!(1798429629000.0)] {
            let rows = valid_items(&json!({"items":[{"text":"新闻时间","ts":ts,"seq":2.0}]}));
            assert_eq!((rows[0].ts, rows[0].seq), (1798429629000, 2));
        }
        for bad in [json!("1798429629000"), json!(0.5), json!(-1), json!(1e17)] {
            assert_eq!(probe_number(&bad), 0);
        }
    }

    #[test]
    fn fallback_reads_body_beyond_preview_limit() {
        let body = format!("{}独立尾标记", "长文测试📰".repeat(4100));
        let rows = split_blocks(&json!({"text":body, "excerpt":"截短预览"}));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, body);
    }

    #[test]
    fn fallback_wrap_time_boundary_and_untrusted_probe() {
        let para = "折行测试".repeat(12);
        let snapshot = json!({"text":format!("{para}\n应连接到上一行\n12:30 这是一则独立消息。")});
        let items = split_blocks(&snapshot);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].text,
            format!("{para}应连接到上一行\n12:30 这是一则独立消息。")
        );
        assert_eq!(
            split_blocks(&json!({"text":"这是一则独立的演练消息。\n".repeat(80)})).len(),
            60
        );
        assert!(blocked_page(&json!({"title":"Security Verification"})));
        assert!(blocked_page(&json!({"excerpt":"请进行安全验证"})));
        let v = valid_items(
            &json!({"items":[null,{"text":45},{"text":" "},{"text":"x".repeat(65537)},{"text":"一条有效消息","ts":-50,"time":[],"seq":"injected"}]}),
        );
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].ts, 0);
        assert_eq!(v[0].seq, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn verification_suppresses_fallback_then_clean_snapshot_recovers() {
        let polls = Arc::new(AtomicUsize::new(0));
        let counter = polls.clone();
        let browser = Browser(Arc::new(move |cmd| {
            let reply = match cmd.action {
                Action::Resolve => {
                    json!({"id":"a","title":"资料站","url":"https://example.invalid"})
                }
                Action::Poll { snapshot: true, .. } => {
                    let i = counter.fetch_add(1, Ordering::Relaxed);
                    json!({"items":[],"snapshot":{"title":if i==1{"验证码 captcha"}else{"普通页面"},"text":"文章没有列表，需要回退到正文提取。"}})
                }
                _ => json!({"items":[]}),
            };
            let _ = cmd.reply.send(Ok(reply));
        }));
        let start = Instant::now();
        let mut run = Some(Run::start(
            browser,
            &json!([]),
            &json!({"maxMinutes":1,"refreshSeconds":0}),
        ));
        let mut count = 0;
        let mut blocked = false;
        loop {
            match Run::next(&mut run).await {
                Event::Step(_, _, text) if text.contains("验证页") => blocked = true,
                Event::Fresh { items, .. } => {
                    assert!(blocked && start.elapsed() >= Duration::from_secs(30));
                    assert_eq!(polls.load(Ordering::Relaxed), 3);
                    count += items.len();
                }
                Event::End(reason) => {
                    assert!(reason.unwrap().contains("自动结束"));
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(count, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn failure_reload_then_button_then_reload_with_minimum_gap() {
        let failures = AtomicUsize::new(0);
        let refreshes = AtomicUsize::new(0);
        let (record, mut calls) = mpsc::unbounded_channel();
        let browser = Browser(Arc::new(move |cmd| {
            record.send((cmd.action.clone(), Instant::now())).unwrap();
            let reply = match cmd.action {
                Action::Resolve => {
                    Ok(json!({"id":"a","title":"资料站","url":"https://example.invalid"}))
                }
                Action::Poll { .. } if failures.fetch_add(1, Ordering::Relaxed) < 3 => {
                    Err("模拟网页进程中断".into())
                }
                Action::Refresh if refreshes.fetch_add(1, Ordering::Relaxed) == 0 => {
                    Ok(json!("刷新"))
                }
                Action::Refresh => Ok(json!("")),
                _ => Ok(json!({"items":[]})),
            };
            let _ = cmd.reply.send(reply);
        }));
        let mut run = Some(Run::start(
            browser,
            &json!([]),
            &json!({"maxMinutes":0.8,"refreshSeconds":1}),
        ));
        while !matches!(Run::next(&mut run).await, Event::End(_)) {}
        let mut actions = Vec::new();
        while let Ok((action, at)) = calls.try_recv() {
            if matches!(action, Action::Refresh | Action::Reload) {
                actions.push((action, at));
            }
        }
        assert_eq!(actions.len(), 4);
        assert!(matches!(actions[0].0, Action::Reload));
        assert!(matches!(actions[1].0, Action::Refresh));
        assert!(matches!(actions[2].0, Action::Refresh));
        assert!(matches!(actions[3].0, Action::Reload));
        assert!(actions[1].1 - actions[0].1 >= Duration::from_secs(15));
        assert!(actions[2].1 - actions[1].1 >= Duration::from_secs(15));
    }
}
