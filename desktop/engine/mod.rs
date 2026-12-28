//! Single-owner background state. A generation is the actual owned future, not a
//! detached task. Replacing it cancels HTTP and timers and drops all unpublished writes.
mod cache;
mod collector;
mod filter;
mod model;
mod queue;

use crate::storage::{Store, dedup::has_time};
use cache::Cache;
use collector::{Browser, Event, Run, Source};
use filter::Completion;
use model::{Kind, Pool};
use queue::{Queue, Retry};
use serde_json::{Value, json};
use std::{cmp::Reverse, collections::VecDeque, pin::Pin, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, sleep_until},
};

type Job<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type Answer = Result<Value, String>;
type Sink = Arc<dyn Fn(Value) + Send + Sync>;

pub struct BrowserCommand {
    pub id: String,
    pub action: BrowserAction,
    pub reply: oneshot::Sender<Answer>,
}

#[derive(Debug, Clone)]
pub enum BrowserAction {
    Resolve,
    Navigate(String),
    Poll {
        snapshot: bool,
        expected_url: String,
    },
    Refresh,
    Reload,
    Retire,
    ScrollTop,
}

struct Request {
    channel: String,
    args: Value,
    settings: Option<Value>,
    reply: oneshot::Sender<Answer>,
}

#[derive(Clone)]
pub struct Engine {
    tx: mpsc::Sender<Request>,
    store: Store,
}

async fn disk(store: &Store, op: impl FnOnce(Store) -> Answer + Send + 'static) -> Answer {
    let store = store.clone();
    tokio::task::spawn_blocking(move || op(store))
        .await
        .map_err(|_| "存储操作中断")?
}

impl Engine {
    /// Spawn inside the desktop Tokio runtime. Callbacks only post messages to the UI thread.
    pub fn spawn(
        store: Store,
        emit: impl Fn(Value) + Send + Sync + 'static,
        browser: impl Fn(BrowserCommand) + Send + Sync + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::channel(64);
        let actor = Actor::new(store.clone(), Arc::new(emit), Browser(Arc::new(browser)));
        tokio::spawn(actor.run(rx));
        Self { tx, store }
    }

    /// Settings override is for trusted callers only. Web messages must never supply it.
    pub async fn request(&self, channel: &str, args: Value, settings: Option<Value>) -> Answer {
        let closed = || "后台任务已结束".to_owned();
        if channel == "settings:test" {
            let config = match settings {
                Some(s) => s,
                None => disk(&self.store, |s| s.settings()).await?,
            };
            return tokio::select! {biased;
                _=self.tx.closed()=>Err(closed()),
                result=model::test(&config)=>result,
            };
        }
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Request {
                channel: channel.into(),
                args,
                settings,
                reply,
            })
            .await
            .map_err(|_| closed())?;
        rx.await.map_err(|_| closed())?
    }
}

fn article_rank(v: &Value) -> Reverse<(u64, u64)> {
    Reverse((
        v["ts"].as_u64().unwrap_or_default(),
        v["arrival"].as_u64().unwrap_or_default(),
    ))
}

/// Both output surfaces keep a stable, time-ordered slice per page. Read
/// the dynamic fields once per item, including when a backfill arrives late.
pub fn limit_articles(items: &mut Vec<Value>, per_source: usize) {
    items.sort_by_cached_key(article_rank);
    queue::cap_per_source(items, per_source, |v| {
        v["originId"].as_str().unwrap_or_default()
    });
}

async fn wait_job(job: &mut Option<Job<Completion>>) -> Completion {
    match job {
        Some(f) => f.await,
        None => std::future::pending().await,
    }
}

async fn wait_until(time: Option<Instant>) {
    match time {
        Some(t) => sleep_until(t).await,
        None => std::future::pending().await,
    }
}

struct Actor {
    store: Store,
    emit: Sink,
    browser: Browser,
    run: Option<Run>,
    sources: Vec<Source>,
    cleared: Option<Instant>,
    summary: String,
    queue: Queue,
    arrival: u64,
    steps: VecDeque<Value>,
    sequence: u64,
    filtering: bool,
    requirement: String,
    batch_size: usize,
    client: Option<reqwest::Client>,
    pool: Pool,
    job: Option<Job<Completion>>,
    job_started: Instant,
    cache_current_batch: bool,
    retry: Retry,
    cache: Cache,
    articles: Vec<Value>,
    total: usize,
    screened: usize,
    passed: usize,
}

impl Actor {
    fn new(store: Store, emit: Sink, browser: Browser) -> Self {
        Self {
            store,
            emit,
            browser,
            run: None,
            sources: vec![],
            cleared: None,
            summary: String::new(),
            queue: Queue::default(),
            arrival: 0,
            steps: VecDeque::new(),
            sequence: 0,
            filtering: false,
            requirement: String::new(),
            batch_size: 8,
            client: None,
            pool: Pool::default(),
            job: None,
            job_started: Instant::now(),
            cache_current_batch: false,
            retry: Retry::default(),
            cache: Cache::default(),
            articles: vec![],
            total: 0,
            screened: 0,
            passed: 0,
        }
    }

    async fn run(mut self, mut rx: mpsc::Receiver<Request>) {
        if let Err(e) = self.load_cache().await {
            self.step("archive", "读取判定缓存失败", &e, 0, 0);
        }
        loop {
            self.dispatch();
            tokio::select! {
                request=rx.recv()=>{
                    let Some(request)=request else{
                        self.stop_all();
                        let _=self.flush().await;
                        break
                    };
                    let shutdown=request.channel=="engine:shutdown";
                    let result=self.command(&request.channel,request.args,request.settings).await;
                    let _=request.reply.send(result);
                    if shutdown{break}
                }
                event=Run::next(&mut self.run)=>self.collect_event(event).await,
                completion=wait_job(&mut self.job)=>self.finish(completion).await,
                _=wait_until(self.retry.due)=>self.retry.due=None,
                _=wait_until(self.cache.due)=>{
                    if let Err(e)=self.flush().await{
                        self.cache.due=Some(Instant::now()+Duration::from_secs(15));
                        self.step("archive","判定缓存写入失败",&e,0,0);
                    }
                }
            }
        }
    }

    async fn load_cache(&mut self) -> Result<(), String> {
        let data = disk(&self.store, |s| s.read_cache()).await?;
        self.cache = Cache::load(&data);
        Ok(())
    }

    async fn flush(&mut self) -> Answer {
        if self.cache.due.is_some() {
            let snapshot = self.cache.snapshot();
            disk(&self.store, move |s| s.save_verdicts(&snapshot)).await?;
            self.cache.due = None;
        }
        Ok(json!({"ok":true}))
    }

    async fn command(&mut self, channel: &str, args: Value, settings: Option<Value>) -> Answer {
        match channel {
            "agent:state" => return Ok(self.state()),
            "collect:start" | "filter:start" => {
                let settings = match settings {
                    Some(s) => s,
                    None => match disk(&self.store, |s| s.settings()).await {
                        Ok(s) => s,
                        Err(e) => {
                            (self.emit)(json!({"type":"error","message":e}));
                            return Err(e);
                        }
                    },
                };
                if channel == "collect:start" && self.run.is_some() {
                    return Ok(json!({"ok":false,"message":"正在抓取"}));
                }
                self.cancel_batch();
                self.configure(&args, &settings);
                if channel == "collect:start" {
                    self.sources.clear();
                    self.sequence = 0;
                    self.steps.clear();
                    self.summary.clear();
                    self.cleared = None;
                    (self.emit)(json!({"type":"reset"}));
                    self.empty_outputs();
                    self.run = Some(Run::start(self.browser.clone(), &args, &settings));
                    self.status("采集已开始");
                    if self.filtering {
                        self.filter_notice();
                    }
                } else {
                    self.reset_articles();
                    self.queue.rescreen();
                    self.filtering = true;
                    self.filter_notice();
                    self.queue_event();
                }
            }
            "collect:stop" => self.stop_collect("已停止"),
            "filter:stop" => self.stop_filter("已停止筛选", false),
            "cache:stats" => return Ok(json!({"size":self.cache.len()})),
            "cache:clear" => {
                let result = disk(&self.store, |s| s.save_cache(&json!({"entries":[]}))).await;
                if result.is_ok() {
                    self.cache = Cache::default();
                    // A request sent before the user's clear may still finish for the panel,
                    // but its old verdicts must not immediately repopulate the cache.
                    self.cache_current_batch = false;
                }
                return Ok(json!({"ok":result.is_ok(),"size":self.cache.len()}));
            }
            "engine:clear" => {
                // Linearize clear with all writes. On failure the active job remains usable.
                let result = disk(&self.store, |s| s.clear_all()).await?;
                self.cancel_batch();
                self.cache = Cache::default();
                self.cleared = Some(Instant::now());
                self.empty_outputs();
                return Ok(result);
            }
            "engine:reset" => {
                // Called on both sides of a restore. The caller flushes before the first reset.
                self.stop_all();
                self.sources.clear();
                self.summary.clear();
                self.steps.clear();
                self.sequence = 0;
                self.cache = Cache::default();
                (self.emit)(json!({"type":"reset"}));
                self.empty_outputs();
                self.load_cache().await?;
            }
            "engine:flush" => return self.flush().await,
            "engine:shutdown" => {
                self.stop_all();
                return self.flush().await;
            }
            _ => return Err("未知后台操作".into()),
        }
        Ok(json!({"ok":true}))
    }

    fn configure(&mut self, args: &Value, settings: &Value) {
        let task = args[0].as_str().unwrap_or_default().trim();
        self.requirement = if task.is_empty() || collector::is_url(task) {
            "输出最新文章的标题和摘要"
        } else {
            task
        }
        .into();
        self.pool = Pool::new(settings);
        self.batch_size = settings["batchSize"]
            .as_f64()
            .unwrap_or(8.)
            .round()
            .clamp(1., 32.) as usize;
    }
    fn filter_notice(&mut self) {
        if self.pool.preferred().is_empty() {
            self.agent_status(filter::PASS, true);
            self.step("agent", "原文透传", filter::PASS, 0, 0);
        } else if self.queue.len() == 0 {
            self.agent_status("等待采集到新内容", false);
        } else {
            self.agent_status(
                &format!("按当前要求筛这次采到的 {} 条", self.queue.len()),
                false,
            );
        }
    }

    fn state(&self) -> Value {
        json!({"running":self.run.is_some(),"agentRunning":self.filtering,"steps":self.steps,
            "articles":self.articles,"rawItems":self.preview(),"rawTotal":self.queue.collected.len(),
            "summary":self.summary,"pending":self.queue.len(),"screened":self.screened,
            "passed":self.passed, "judged":self.screened.saturating_sub(self.passed),
            "passthrough":self.filtering && self.pool.preferred().is_empty(),"sources":self.sources})
    }
    fn preview(&self) -> Vec<Value> {
        self.queue
            .collected
            .iter()
            .take(8)
            .map(|i| {
                let text = if !i.time.is_empty() && !has_time(&i.text) {
                    format!("{} {}", i.time, i.text)
                } else {
                    i.text.clone()
                };
                let origin = if self.sources.len() > 1 {
                    i.origin.as_str()
                } else {
                    ""
                };
                json!({"text":text,"origin":origin})
            })
            .collect()
    }
    fn status(&self, message: &str) {
        (self.emit)(json!({"type":"status","running":self.run.is_some(),"message":message}));
    }
    fn agent_status(&self, message: &str, warn: bool) {
        (self.emit)(
            json!({"type":"agent-status","running":self.filtering,"message":message,"tone":if warn{"warn"}else{""}}),
        );
    }
    fn queue_event(&self) {
        (self.emit)(
            json!({"type":"queue","pending":self.queue.len(),"agentRunning":self.filtering}),
        );
    }
    fn sources_event(&self) {
        (self.emit)(json!({"type":"sources","sources":self.sources}));
    }
    fn raw_event(&self) {
        let totals: Vec<_> = self.sources.iter().map(|source| source.total).collect();
        (self.emit)(
            json!({"type":"raw","items":self.preview(),"total":self.queue.collected.len(),"totals":totals}),
        );
    }
    fn step(&mut self, action: &str, input: &str, result: &str, action_ms: u64, model_ms: u64) {
        self.sequence += 1;
        let step = json!({"index":self.sequence,"thought":"","action":action,"input":input,"result":result,"actionMs":action_ms,"modelMs":model_ms});
        (self.emit)(json!({"type":"step","step":step}));
        self.steps.push_back(step);
        if self.steps.len() > 200 {
            self.steps.pop_front();
        }
    }

    fn reset_articles(&mut self) {
        self.articles.clear();
        self.total = 0;
        self.screened = 0;
        self.passed = 0;
        (self.emit)(json!({"type":"articles","articles":[]}));
    }
    fn empty_outputs(&mut self) {
        self.reset_articles();
        self.arrival = 0;
        self.queue = Queue::default();
        for source in &mut self.sources {
            source.total = 0;
        }
        self.sources_event();
        self.raw_event();
        self.queue_event();
    }
    fn cancel_batch(&mut self) {
        self.retry = Retry::default();
        if self.job.take().is_some() {
            self.idle(0);
        }
    }
    fn stop_filter(&mut self, message: &str, warn: bool) {
        let was_running = self.filtering;
        self.filtering = false;
        self.cancel_batch();
        self.pool = Pool::default();
        if was_running {
            self.agent_status(message, warn);
        }
    }
    fn stop_collect(&mut self, message: &str) {
        if self.run.take().is_some() {
            for source in &self.sources {
                self.browser.retire(&source.id);
            }
            self.summary = message.into();
            self.status(message);
        }
    }
    fn stop_all(&mut self) {
        self.stop_collect("已停止");
        self.stop_filter("已停止筛选", false);
    }
    fn report_excess(&mut self, dropped: usize) {
        if dropped != 0 {
            self.step(
                "agent",
                "队列排不下",
                &format!("筛选跟不上采集，{dropped} 条最旧的没能送去判定"),
                0,
                0,
            );
        }
    }

    async fn collect_event(&mut self, event: Event) {
        match event {
            Event::Start(sources) => {
                let names = sources
                    .iter()
                    .map(|s| s.label.as_str())
                    .collect::<Vec<_>>()
                    .join(" + ");
                self.sources = sources;
                self.sources_event();
                self.step("collect", &names, "开始采集", 0, 0);
            }
            Event::Step(action, label, detail) => self.step(action, &label, &detail, 0, 0),
            Event::Status(message) => self.status(&message),
            Event::Closed(slot) => {
                self.sources[slot].dead = true;
                self.step(
                    "collect",
                    &self.sources[slot].label.clone(),
                    "标签页已关闭，停止采集该来源",
                    0,
                    0,
                );
                self.sources_event();
            }
            Event::End(Ok(reason)) => self.stop_collect(&reason),
            Event::End(Err(message)) => {
                self.stop_collect(&message);
                (self.emit)(json!({"type":"error","message":message}));
            }
            Event::Fresh {
                slot,
                mut items,
                round,
                start,
            } => {
                if self.cleared.is_some_and(|at| start < at) {
                    return;
                }
                let count = items.len();
                let source = &mut self.sources[slot];
                source.total += count;
                let label = source.label.clone();
                let total = source.total;
                self.arrival += count as u64;
                for (idx, item) in items.iter_mut().enumerate() {
                    item.arrival = self.arrival - idx as u64;
                }
                let values = items.iter().map(|i| json!(i)).collect::<Vec<_>>();
                if let Err(e) = disk(&self.store, move |s| s.save_pool(&values)).await {
                    self.step("archive", "采集池写入失败", &e, 0, 0);
                }
                let dropped = self.queue.add(items);
                self.report_excess(dropped);
                self.step(
                    "collect",
                    &label,
                    &format!("第 {round} 轮新增 {count} 条，这个站累计 {total} 条"),
                    0,
                    0,
                );
                self.raw_event();
                self.queue_event();
                self.status(&format!("采集到新内容：{label} +{count}"));
            }
        }
    }

    fn model_notice(&mut self, note: &str) {
        self.step("agent", "模型", note, 0, 0);
        self.agent_status(note, true);
    }

    fn dispatch(&mut self) {
        if !self.filtering || self.job.is_some() || self.retry.due.is_some() {
            return;
        }
        let Some(batch) = self.queue.take(self.batch_size) else {
            return;
        };
        if self.pool.restore() {
            self.model_notice(&format!("回头试试主模型 {}", self.pool.preferred()));
        }
        if self.client.is_none() && !self.pool.preferred().is_empty() {
            self.client = model::client().ok();
        }
        self.job_started = Instant::now();
        self.cache_current_batch = true;
        (self.emit)(
            json!({"type":"filtering","active":true,"count":batch.items.len(),"pending":self.queue.len(),
            "model":self.pool.preferred(),"passthrough":self.pool.preferred().is_empty(),"retry":self.retry.network}),
        );
        self.job = Some(Box::pin(filter::prepare(
            batch,
            self.pool.clone(),
            self.requirement.clone(),
            &mut self.cache,
            self.client.clone(),
        )));
    }
    fn idle(&self, count: usize) {
        (self.emit)(
            json!({"type":"filtering","active":false,"count":count,"pending":self.queue.len(),"screened":self.screened,
                "judged":self.screened.saturating_sub(self.passed), "passed":self.passed,
                "passthrough":self.pool.preferred().is_empty(), "model":self.pool.preferred()}),
        );
    }

    async fn finish(&mut self, completion: Completion) {
        self.job = None;
        self.pool = completion.pool;
        for note in completion.notes {
            self.model_notice(&note);
        }
        let count = completion.batch.items.len();
        let elapsed = self.job_started.elapsed().as_millis() as u64;
        match completion.result {
            Err(error) => {
                let dropped = self.queue.requeue(completion.batch);
                self.report_excess(dropped);
                self.queue_event();
                if let Some(delay) = self.retry.fail(error.kind) {
                    let reason = match error.kind {
                        Kind::Network | Kind::Rate if self.retry.network > 1 => {
                            format!("第 {} 次重连失败，{delay} 秒后再试", self.retry.network - 1)
                        }
                        Kind::Network | Kind::Rate => format!("连不上模型，{delay} 秒后重连"),
                        Kind::Response => format!("模型输出异常，{delay} 秒后重试"),
                        _ => format!("模型配置错误，{delay} 秒后重试"),
                    };
                    self.step(
                        "agent",
                        &reason,
                        &format!("{}，这 {count} 条已退回队列", error.message),
                        elapsed,
                        elapsed,
                    );
                    self.agent_status(&reason, true);
                } else {
                    self.step("agent", "筛选已暂停", &error.message, elapsed, elapsed);
                    self.stop_filter(&format!("筛选失败已暂停：{}", error.message), true);
                }
            }
            Ok(result) => {
                if self.retry.network != 0 {
                    self.step("agent", "重连成功", "模型接口已恢复", 0, 0);
                    self.agent_status("重连成功，继续筛选", false);
                }
                self.retry = Retry::default();
                self.screened += count;
                if result.asked == 0 && result.cached == 0 {
                    self.passed += count;
                }
                if self.cache_current_batch {
                    for (key, value) in result.writes {
                        self.cache.put(key, value);
                    }
                }
                let n = result.articles.len();
                if n != 0 {
                    self.publish(result.articles).await;
                }
                let label = match (result.asked, result.cached) {
                    (0, 0) => "原文透传，未进行模型筛选",
                    (0, _) => "全部命中缓存",
                    (_, 0) => "模型筛选",
                    _ => "模型筛选（部分命中缓存）",
                };
                let mut details = vec![format!(
                    "本批 {count} 条中输出 {n} 篇，累计 {} 篇",
                    self.total
                )];
                if result.cached > 0 {
                    details.push(format!("{} 条走缓存，未消耗 token", result.cached));
                }
                if result.asked > 0 {
                    details.push(format!("{} 条问了 {}", result.asked, self.pool.preferred()));
                }
                if !result.usage.is_empty() {
                    details.push(result.usage);
                }
                self.step(
                    "agent",
                    label,
                    &details.join("，"),
                    elapsed,
                    if result.asked > 0 { elapsed } else { 0 },
                );
            }
        }
        self.idle(count);
    }

    async fn publish(&mut self, fresh: Vec<Value>) {
        self.total += fresh.len();
        self.articles.extend_from_slice(&fresh);
        limit_articles(&mut self.articles, 300);
        (self.emit)(json!({"type":"articles","fresh":fresh}));
        let requirement = self.requirement.clone();
        match disk(&self.store, move |s| s.save_articles(&fresh, &requirement)).await {
            Ok(mut saved) if saved["added"].as_u64().unwrap_or_default() > 0 => {
                saved["type"] = json!("archived");
                (self.emit)(saved);
            }
            Err(e) => self.step("archive", "入库失败", &e, 0, 0),
            _ => {}
        }
    }
}
