//! Uses the real on-disk store. BrowserCommand is intercepted, so these cases do not
//! claim coverage of DOM extraction or a live website.
use search_agent::{
    engine::{BrowserAction, BrowserCommand, Engine},
    storage::Store,
};
use serde_json::{Value, json};
use std::{fs, time::Duration};
use tokio::{
    sync::mpsc::{self, UnboundedReceiver},
    time::timeout,
};

struct Test {
    engine: Engine,
    browser: UnboundedReceiver<BrowserCommand>,
    events: UnboundedReceiver<Value>,
    store: Store,
    _dir: tempfile::TempDir,
}

impl Test {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("data"), dir.path().join("backups"));
        let (messages, events) = mpsc::unbounded_channel();
        let (browser_tx, browser) = mpsc::unbounded_channel();
        let engine = Engine::spawn(
            store.clone(),
            move |v| {
                let _ = messages.send(v);
            },
            move |v| {
                let _ = browser_tx.send(v);
            },
        );
        Self {
            engine,
            browser,
            events,
            store,
            _dir: dir,
        }
    }
    async fn cmd(&self, channel: &str, args: Value) -> Value {
        self.engine
            .request(
                channel,
                args,
                Some(json!({"batchSize":1,"refreshSeconds":0})),
            )
            .await
            .unwrap()
    }
    async fn state(&self) -> Value {
        self.cmd("agent:state", json!([])).await
    }
    async fn event(&mut self, kind: &str) -> Value {
        timeout(Duration::from_secs(5), async {
            loop {
                let event = self.events.recv().await.unwrap();
                if event["type"] == kind {
                    return event;
                }
            }
        })
        .await
        .unwrap()
    }
    async fn next(&mut self) -> BrowserCommand {
        timeout(Duration::from_secs(5), self.browser.recv())
            .await
            .unwrap()
            .unwrap()
    }
    async fn poll(&mut self) -> BrowserCommand {
        loop {
            let cmd = self.next().await;
            match cmd.action {
                BrowserAction::Resolve => {
                    let id = if cmd.id.is_empty() {
                        "current"
                    } else {
                        cmd.id.as_str()
                    };
                    cmd.reply.send(Ok(json!({"id":id,"title":format!("站点{id} - 资料"),"url":format!("https://example.invalid/{id}")}))).unwrap();
                }
                BrowserAction::ScrollTop => cmd.reply.send(Ok(Value::Null)).unwrap(),
                BrowserAction::Poll { .. } => return cmd,
                other => panic!("unexpected command {other:?}"),
            }
        }
    }
}

#[tokio::test]
async fn independent_readers_clean_pool_restart_and_archive() {
    let mut test = Test::new();
    test.cmd("collect:start", json!(["", ["a", "a", "b", "ignored"]]))
        .await;
    let first = test.poll().await;
    let delayed = test.poll().await;
    assert_ne!(first.id, delayed.id);
    let site = first.id.clone();
    let text = "21:30:43 这条财经新闻的正文真的提到了人机验证，并且不应丢失。";
    let items = json!([{"text":"更早消息，保留此前报道。","ts":10},{"text":format!("{text} 相似文章 转发"),"ts":20,"seq":2},{"text":format!("{text} 推荐阅读 新转发"),"ts":20,"seq":3}]);
    first
        .reply
        .send(Ok(json!({"items":items,"snapshot":{"title":"人机验证"}})))
        .unwrap();
    let raw = loop {
        let v = test.event("raw").await;
        if v["total"] == 2 {
            break v;
        }
    };
    assert_eq!(raw["items"][0]["text"], text);
    assert_eq!(raw["items"][0]["origin"], format!("站点{site}"));
    delayed.reply.send(Ok(Value::Null)).unwrap();
    loop {
        let sources = test.event("sources").await;
        if sources["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["dead"] == true)
        {
            break;
        }
    }
    assert_eq!(test.state().await["running"], true);
    let second = test.poll().await;
    assert_eq!(second.id, site);
    second.reply.send(Ok(json!({"items":[{"text":format!("{text} 相似文章 长尾继续增长"),"ts":20},{"text":"新到消息，确认这是另一条新闻。","ts":30}]}))).unwrap();
    assert_eq!(test.event("raw").await["total"], 3);
    test.cmd("collect:stop", json!([])).await;
    for _ in 0..2 {
        assert!(matches!(test.next().await.action, BrowserAction::Retire));
    }
    let pool = fs::read_dir(test.store.root().join("pool"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let rows = fs::read_to_string(pool).unwrap();
    assert_eq!(rows.lines().count(), 3);
    assert!(!rows.contains("相似文章"));
    let restart = Store::new(test.store.root().into(), test.store.backups().into());
    assert_eq!(
        restart.save_pool(&[json!({"text":text})]).unwrap()["added"],
        0
    );

    test.cmd("filter:start", json!(["必须保存这条要求"])).await;
    for _ in 0..3 {
        let fresh = loop {
            let msg = test.event("articles").await;
            if msg["fresh"].is_array() {
                break msg;
            }
        };
        assert_eq!(fresh["fresh"][0]["originId"], site);
        assert!(
            fresh["fresh"][0]["match"]
                .as_str()
                .unwrap()
                .contains("未进行模型筛选")
        );
        let archived = test.event("archived").await;
        assert_eq!(archived["added"], 1);
        let day = test
            .store
            .read_day(archived["date"].as_str().unwrap())
            .unwrap();
        assert_eq!(day["items"][0]["requirement"], "必须保存这条要求");
    }
    let state = test.state().await;
    assert_eq!(state["screened"], 3);
    assert_eq!(state["passthrough"], true);
    assert_eq!(state["passed"], 3);
    assert_eq!(state["judged"], 0);
    assert_eq!(state["articles"][0]["ts"], 30);
    assert_eq!(state["running"], false);
    assert_eq!(state["agentRunning"], true);
    assert_eq!(test.cmd("engine:clear", json!([])).await["total"], 3);
    assert_eq!(test.state().await["rawTotal"], 0);
    assert!(
        test.store
            .list_days()
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
    test.cmd("engine:shutdown", json!([])).await;
}

#[tokio::test]
async fn rescreen_uses_latest_300_per_source_without_trimming_the_pool_or_totals() {
    let mut test = Test::new();
    test.cmd("collect:start", json!(["", ["a", "b"]])).await;
    let polls = [test.poll().await, test.poll().await];
    assert_ne!(polls[0].id, polls[1].id);
    for page in polls {
        let n = if page.id == "a" { 308 } else { 315 };
        // Ascending timestamps make truncation by input order detectable.
        let rows: Vec<_> = (1..=n)
            .map(|i| json!({"text":format!("来源 {} 的独立快讯编号 {i}。",page.id),"ts":i}))
            .collect();
        page.reply.send(Ok(json!({"items":rows}))).unwrap();
    }
    while test.event("raw").await["total"] != 600 {}
    test.cmd("collect:stop", json!([])).await;
    let state = test.state().await;
    assert_eq!(state["sources"][0]["total"], 308);
    assert_eq!(state["sources"][1]["total"], 315);
    assert_eq!(state["rawTotal"], 600);
    assert_eq!(state["screened"], 0);
    assert_eq!(test.store.list_days().unwrap(), json!([]));
    let pool: usize = fs::read_dir(test.store.root().join("pool"))
        .unwrap()
        .map(|entry| {
            fs::read_to_string(entry.unwrap().path())
                .unwrap()
                .lines()
                .count()
        })
        .sum();
    assert_eq!(pool, 623);

    test.engine
        .request(
            "filter:start",
            json!(["重新筛选"]),
            Some(json!({"batchSize":32})),
        )
        .await
        .unwrap();
    let mut archived = 0;
    while archived < 600 {
        archived += test.event("archived").await["added"].as_u64().unwrap();
    }
    let state = test.state().await;
    assert_eq!(state["screened"], 600);
    assert_eq!(state["passed"], 600);
    assert_eq!(state["pending"], 0);
    assert_eq!(archived, 600);
    for (id, last) in [("a", 308), ("b", 315)] {
        let mut timestamps = state["articles"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["originId"] == id)
            .map(|r| r["ts"].as_u64().unwrap())
            .collect::<Vec<_>>();
        timestamps.sort_unstable();
        assert_eq!(timestamps, (last - 299..=last).collect::<Vec<_>>());
    }
    test.cmd("engine:shutdown", json!([])).await;
}

#[tokio::test]
async fn stop_in_flight_and_restart_current_tab() {
    let mut test = Test::new();
    test.cmd("collect:start", json!(["localhost:8123"])).await;
    let open = test.next().await;
    assert!(matches!(open.action, BrowserAction::Navigate(_)));
    open.reply.send(Ok(json!(true))).unwrap();
    let stale = test.poll().await;
    assert_eq!(stale.id, "current");
    test.cmd("collect:stop", json!([])).await;
    assert!(stale.reply.is_closed());
    assert!(matches!(test.next().await.action, BrowserAction::Retire));
    test.cmd("collect:start", json!([""])).await;
    let active = test.poll().await;
    assert_eq!(active.id, "current");
    assert!(matches!(
        active.action,
        BrowserAction::Poll { snapshot: true, .. }
    ));
    active.reply.send(Ok(Value::Null)).unwrap();
    assert!(matches!(test.next().await.action, BrowserAction::Retire));
    assert_eq!(test.state().await["running"], false);
    test.cmd("engine:shutdown", json!([])).await;
}

#[tokio::test]
async fn failed_archive_never_reports_success_and_rescreen_retries() {
    let mut test = Test::new();
    test.cmd("collect:start", json!([""])).await;
    test.poll()
        .await
        .reply
        .send(Ok(
            json!({"items":[{"text":"这是一条模拟的归档失败测试消息。"}]}),
        ))
        .unwrap();
    while test.event("raw").await["total"] != 1 {}
    test.cmd("collect:stop", json!([])).await;
    let archive = test.store.root().join("archive");
    fs::write(&archive, "模拟路径被其他文件占用").unwrap();
    test.cmd("filter:start", json!([""])).await;
    loop {
        let event = timeout(Duration::from_secs(3), test.events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_ne!(event["type"], "archived");
        if event["step"]["input"] == "入库失败" {
            break;
        }
    }
    fs::remove_file(archive).unwrap();
    test.cmd("filter:start", json!([""])).await;
    assert_eq!(test.event("archived").await["added"], 1);
    test.cmd("engine:shutdown", json!([])).await;
}

#[tokio::test]
async fn timed_out_poll_and_clear_during_poll_do_not_reinsert_stale_items() {
    let mut test = Test::new();
    test.cmd("collect:start", json!([""])).await;
    let timeout_reply = test.poll().await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(16)).await;
    tokio::time::resume();
    loop {
        let step = test.event("step").await;
        if step["step"]["result"]
            .as_str()
            .unwrap()
            .contains("本轮读取网页失败")
        {
            break;
        }
    }
    assert!(timeout_reply.reply.is_closed());
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::time::resume();
    let in_flight = test.poll().await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(test.cmd("engine:clear", json!([])).await["cleared"], true);
    in_flight
        .reply
        .send(Ok(json!({"items":[{"text":"这是清空之前抓到的历史内容"}]})))
        .unwrap();
    while test.event("step").await["step"]["result"] != "已恢复采集" {}
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3)).await;
    tokio::time::resume();
    let next = test.poll().await;
    assert_eq!(test.state().await["rawTotal"], 0);
    next.reply
        .send(Ok(
            json!({"items":[{"text":"清空后新页面产生的独立实时消息。"}]}),
        ))
        .unwrap();
    while test.event("raw").await["total"] != 1 {}
    let state = test.state().await;
    assert_eq!(state["pending"], 1);
    assert_eq!(
        state["rawItems"][0]["text"],
        "清空后新页面产生的独立实时消息。"
    );
    test.cmd("engine:shutdown", json!([])).await;
}
