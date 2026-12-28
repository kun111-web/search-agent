//! A loopback HTTP peer whose reply is held by the test. No vendor endpoints,
//! local user settings or production credentials.
use search_agent::{
    engine::{BrowserAction, Engine},
    storage::Store,
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::mpsc::{self, UnboundedReceiver},
    time::timeout,
};

const DEADLINE: Duration = Duration::from_secs(6);
struct Request {
    socket: TcpStream,
    path: String,
    auth: String,
    body: Value,
}

impl Request {
    async fn read(socket: TcpStream) -> Self {
        let mut r = BufReader::new(socket);
        let mut line = String::new();
        r.read_line(&mut line).await.unwrap();
        let path = line.split_whitespace().nth(1).unwrap().to_string();
        let mut auth = String::new();
        let mut n = 0;
        loop {
            line.clear();
            assert_ne!(r.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (key, val) = line.split_once(':').unwrap();
            match key.to_ascii_lowercase().as_str() {
                "authorization" => auth = val.trim().into(),
                "content-length" => n = val.trim().parse().unwrap(),
                _ => {}
            }
        }
        assert!(n < 1_000_000);
        let mut bytes = vec![0; n];
        r.read_exact(&mut bytes).await.unwrap();
        Self {
            socket: r.into_inner(),
            path,
            auth,
            body: serde_json::from_slice(&bytes).unwrap(),
        }
    }

    async fn write(mut self, status: u16, body: &str, extra: usize) {
        let headers = format!(
            "HTTP/1.1 {status} Stub\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            body.len() + extra
        );
        let _ = self.socket.write_all(headers.as_bytes()).await;
        let _ = self.socket.write_all(body.as_bytes()).await;
        let _ = self.socket.shutdown().await;
    }

    async fn respond(self, status: u16, value: Value) {
        self.write(status, &value.to_string(), 0).await;
    }
}

struct Fixture {
    count: Arc<AtomicUsize>,
    server: TcpListener,
    engine: Engine,
    store: Store,
    settings: Value,
    events: UnboundedReceiver<Value>,
    _temp: tempfile::TempDir,
}

impl Fixture {
    async fn new(count: usize) -> Self {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", server.local_addr().unwrap());
        let settings = json!({"model":"primary","baseUrl":format!("{url}/responses/"),"apiKey":"stub-primary","apiFormat":"chat",
            "fallbackModel":"secondary","fallbackBaseUrl":format!("{url}/chat/completions"),"fallbackApiKey":"stub-secondary","fallbackApiFormat":"responses","batchSize":1});
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path().join("state"), temp.path().join("backup"));
        let (tx, events) = mpsc::unbounded_channel();
        let count = Arc::new(AtomicUsize::new(count));
        let feed = count.clone();
        let engine = Engine::spawn(
            store.clone(),
            move |e| {
                let _ = tx.send(e);
            },
            move |cmd| {
                let reply = match cmd.action {
                    BrowserAction::Resolve => {
                        json!({"id":"a","title":"资料站","url":"http://example.invalid/a"})
                    }
                    BrowserAction::Poll { .. } => {
                        let count = feed.load(Ordering::Relaxed);
                        json!({"items":(1..=count).map(|i|json!({"text":format!("第{i}条测试新闻，来自资料站的独立模拟正文。"),"ts":i})).collect::<Vec<_>>() })
                    }
                    _ => Value::Null,
                };
                let _ = cmd.reply.send(Ok(reply));
            },
        );
        Self {
            count,
            server,
            engine,
            store,
            settings,
            events,
            _temp: temp,
        }
    }

    async fn cmd(&self, name: &str) -> Value {
        timeout(
            DEADLINE,
            self.engine
                .request(name, json!(["主题"]), Some(self.settings.clone())),
        )
        .await
        .unwrap()
        .unwrap()
    }

    async fn collect(&mut self) {
        self.cmd("collect:start").await;
        self.wait(|e| e["type"] == "raw" && e["total"] != 0).await;
        self.cmd("collect:stop").await;
    }

    async fn wait(&mut self, predicate: impl Fn(&Value) -> bool) -> Value {
        timeout(DEADLINE, async {
            loop {
                let item = self.events.recv().await.unwrap();
                assert!(!item.to_string().contains("stub-primary"));
                assert!(!item.to_string().contains("stub-secondary"));
                if predicate(&item) {
                    return item;
                }
            }
        })
        .await
        .unwrap()
    }

    async fn idle(&mut self, n: usize) {
        self.wait(|e| e["type"] == "filtering" && e["active"] == false && e["screened"] == n)
            .await;
    }

    async fn next(&self) -> Request {
        timeout(DEADLINE, async {
            Request::read(self.server.accept().await.unwrap().0).await
        })
        .await
        .unwrap()
    }

    async fn test_probe(&self, reply: impl AsyncFnOnce(Request)) -> Value {
        let (result, _) = timeout(DEADLINE, async {
            tokio::join!(self.cmd("settings:test"), async {
                reply(self.next().await).await
            })
        })
        .await
        .unwrap();
        result["main"].clone()
    }
}

fn chat(text: &str) -> Value {
    json!({"choices":[{"message":{"content":text}}]})
}
fn accept(label: &str) -> Value {
    let mut v = chat(
        &json!({"articles":[{"index":1,"title":label,"summary":"模拟摘要","match":"符合条件"}]})
            .to_string(),
    );
    v["usage"] = json!({"prompt_tokens":30,"completion_tokens":10,"prompt_cache_hit_tokens":20});
    v
}

#[tokio::test]
async fn both_formats_endpoint_replacement_and_test_connection() {
    let t = Fixture::new(0).await;
    let (result,_)=timeout(DEADLINE,async{
        tokio::join!(t.cmd("settings:test"),async{
            for _ in 0..2{
                let req=t.next().await;
                let b=&req.body;
                match req.path.as_str(){
                    "/v1/chat/completions"=>{
                        assert_eq!(req.auth,"Bearer stub-primary");
                        assert_eq!(b["model"],"primary");
                        assert_eq!(b["messages"][0]["role"],"system");
                        assert!(b["messages"][1]["content"].as_str().unwrap().contains(r#"{"ok":true}"#));
                        assert_eq!(b["thinking"]["type"],"disabled");
                        assert!(b.get("input").is_none());
                        assert_eq!(b["response_format"]["type"],"json_object");
                        req.respond(200,chat("```json\n{\"ok\":true}\n```")).await;
                    }
                    "/v1/responses"=>{
                        assert_eq!(req.auth,"Bearer stub-secondary");
                        assert_eq!(b["model"],"secondary");
                        assert!(b["instructions"].as_str().unwrap().contains("JSON"));
                        assert_eq!(b["input"][0]["role"],"user");
                        assert_eq!(b["input"].as_array().unwrap().len(),1);
                        assert!(b.get("messages").is_none() && b.get("thinking").is_none() && b.get("response_format").is_none());
                        assert_eq!(b["store"],false);
                        assert_eq!(b["text"]["format"]["type"],"json_object");
                        req.respond(200,json!({"output":[{"type":"reasoning"},{"type":"message","content":[{"type":"output_text","text":"{\"ok\":"},{"type":"output_text","text":"true}"}]}]})).await;
                    }
                    other=>panic!("{other}")
                }
            }
        })
    }).await.unwrap();
    assert_eq!(result["main"]["ok"], true);
    assert_eq!(result["fallback"]["ok"], true);
    t.cmd("engine:shutdown").await;
}

#[tokio::test]
async fn error_classification_json_refusal_and_no_echo() {
    let mut t = Fixture::new(0).await;
    t.settings["fallbackApiKey"] = json!("");
    t.settings["apiFormat"] = json!("invalid");
    for (status, payload, kind, reason) in [
        (
            401,
            json!({"error":{"message":"stub-primary"}}),
            "auth",
            "HTTP 401",
        ),
        (403, json!({}), "auth", "HTTP 403"),
        (429, Value::Null, "rate", "HTTP 429"),
        (400, json!({}), "model", "HTTP 400"),
        (404, json!({}), "model", "HTTP 404"),
        (503, json!({}), "network", "HTTP 503"),
        (200, chat("Pong! stub-primary"), "response", "不是有效"),
        (
            200,
            chat(r#"{"ok":<|TOOL_CALL|>true}"#),
            "response",
            "不是有效",
        ),
        (200, chat(""), "response", "没有返回正文"),
        (200, chat(r#"[{"ok":true}]"#), "response", "不是有效"),
        (200, chat(r#"{"ok":"true"}"#), "response", "预期返回"),
        (200, chat(r#"{"ok":false}"#), "response", "预期返回"),
        (200, Value::Null, "response", "没有返回正文"),
        (
            200,
            json!({"choices":[{"finish_reason":"length"}]}),
            "response",
            "截断",
        ),
        (
            200,
            json!({"choices":[{"message":{"refusal":"拒绝"}}]}),
            "response",
            "拒绝",
        ),
        (
            200,
            json!({"output":[{"content":[{"type":"refusal"}]}]}),
            "response",
            "拒绝",
        ),
        (
            200,
            json!({"status":"incomplete","output_text":"{\"ok\":true}"}),
            "response",
            "未完成",
        ),
        (
            200,
            json!({"output":[{"type":"reasoning"}]}),
            "response",
            "思考内容",
        ),
    ] {
        let result = t
            .test_probe(async |request| {
                assert_eq!(request.path, "/v1/chat/completions");
                request.respond(status, payload).await;
            })
            .await;
        assert_eq!(result["ok"], false);
        assert_eq!(result["kind"], kind);
        assert!(
            result["message"].as_str().unwrap().contains(reason),
            "{result}"
        );
        assert!(!result.to_string().contains("stub-primary"));
    }
    for (status, kind) in [(200, "network"), (429, "rate")] {
        let result = t
            .test_probe(async |r| {
                r.write(status, "cut off", 4096).await;
            })
            .await;
        assert_eq!(result["kind"], kind);
    }
    t.cmd("engine:shutdown").await;
}

#[tokio::test]
async fn failover_sticks_then_recovers_actual_cache_partition() {
    let mut t = Fixture::new(3).await;
    t.collect().await;
    t.cmd("filter:start").await;
    let first = t.next().await;
    assert_eq!(first.path, "/v1/chat/completions");
    assert!(
        first.body["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("第3条")
    );
    assert!(
        first.body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("页面：http://example.invalid/a")
    );
    first.respond(503, json!({"message":"stub-primary"})).await;
    for i in [3, 2] {
        let backup = t.next().await;
        assert_eq!(backup.path, "/v1/responses");
        assert!(
            backup.body["input"][0]["content"]
                .as_str()
                .unwrap()
                .contains(&format!("第{i}条"))
        );
        if i == 2 {
            backup
                .respond(200, json!({"output_text":"{\"articles\":[]}"}))
                .await;
        } else {
            backup.respond(200,json!({"output_text":"{\"articles\":[{\"index\":1,\"title\":\"备用命中\"}]}","usage":{"input_tokens":40,"output_tokens":12,"input_tokens_details":{"cached_tokens":25}}})).await;
        }
    }
    let third = t.next().await;
    assert_eq!(third.path, "/v1/responses");
    third.respond(429, json!({})).await;
    let primary = t.next().await;
    assert_eq!(primary.path, "/v1/chat/completions");
    primary.respond(200, accept("主模型命中")).await;
    t.idle(3).await;
    let state = t.cmd("agent:state").await;
    assert_eq!(state["articles"].as_array().unwrap().len(), 2);
    assert_eq!(state["articles"][0]["title"], "备用命中");
    assert_eq!(state["articles"][1]["title"], "主模型命中");
    assert!(
        state["steps"]
            .to_string()
            .contains("52 token（前缀缓存 25）")
    );
    assert!(
        state["steps"]
            .to_string()
            .contains("40 token（前缀缓存 20）")
    );
    t.cmd("engine:flush").await;
    let cache = t.store.read_cache().unwrap();
    let rows = cache["entries"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let prefix = |n: usize| {
        rows[n][0]
            .as_str()
            .unwrap()
            .split(':')
            .next()
            .unwrap()
            .to_string()
    };
    assert_eq!(prefix(0), prefix(1));
    assert_ne!(prefix(0), prefix(2));
    assert!(rows[1][1].is_null());
    t.cmd("engine:reset").await;
    assert_eq!(t.cmd("cache:stats").await["size"], 3);
    t.settings["model"] = json!("");
    t.collect().await;
    t.cmd("filter:start").await;
    let miss = t.next().await;
    assert_eq!(miss.path, "/v1/responses");
    assert!(
        miss.body["input"][0]["content"]
            .as_str()
            .unwrap()
            .contains("第1条")
    );
    miss.respond(200, json!({"output_text":"{\"articles\":[]}"}))
        .await;
    t.idle(3).await;
    assert_eq!(t.cmd("cache:stats").await["size"], 4);
    assert_eq!(t.cmd("cache:clear").await["size"], 0);
    assert_eq!(t.store.read_cache().unwrap()["entries"], json!([]));
    t.cmd("engine:shutdown").await;
}

#[tokio::test]
async fn stale_reply_cannot_write_or_finish_new_generation() {
    for transition in [
        "filter:start",
        "filter:stop",
        "collect:start",
        "engine:clear",
    ] {
        let mut t = Fixture::new(1).await;
        t.collect().await;
        t.cmd("filter:start").await;
        let old = t.next().await;
        match transition {
            "filter:stop" => {
                t.cmd(transition).await;
                t.cmd("filter:start").await;
            }
            "filter:start" => {
                t.cmd(transition).await;
            }
            "engine:clear" => {
                t.cmd(transition).await;
                t.collect().await;
            }
            _ => t.collect().await,
        }
        let new = t.next().await;
        old.respond(200, accept("过期判定")).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(t.cmd("agent:state").await["articles"], json!([]));
        assert_eq!(t.cmd("cache:stats").await["size"], 0);
        assert_eq!(t.store.list_days().unwrap(), json!([]));
        new.respond(200, accept("本轮命中")).await;
        t.idle(1).await;
        let state = t.cmd("agent:state").await;
        assert_eq!(state["articles"][0]["title"], "本轮命中");
        assert_eq!(state["articles"].as_array().unwrap().len(), 1);
        t.cmd("engine:shutdown").await;
        assert!(
            !t.store
                .read_cache()
                .unwrap()
                .to_string()
                .contains("过期判定")
        );
    }
}

#[tokio::test]
async fn malformed_verdict_retries_six_times_config_thrice_then_pauses() {
    for (status, limit) in [(200, 6), (401, 3)] {
        let mut t = Fixture::new(1).await;
        if status == 401 {
            t.settings["fallbackApiKey"] = json!("");
        }
        t.collect().await;
        t.cmd("filter:start").await;
        for n in 1..=limit {
            let req = t.next().await;
            assert_eq!(req.path, "/v1/chat/completions");
            req.respond(status, chat(r#"{"articles":[{"index":1}]}"#))
                .await;
            t.idle(0).await;
            let state = t.cmd("agent:state").await;
            assert_eq!(state["agentRunning"], n < limit);
            assert_eq!(state["pending"], 1);
            assert_eq!(t.cmd("cache:stats").await["size"], 0);
            // Advance the same Tokio clock used by the scheduling actor. Never wait
            // on a socket with time paused, as that may trigger reqwest's own timeout.
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(4 * n + 1)).await;
            tokio::time::resume();
        }
        assert!(
            timeout(Duration::from_millis(50), t.server.accept())
                .await
                .is_err()
        );
        t.cmd("filter:start").await;
        t.next().await.respond(200, accept("恢复")).await;
        t.idle(1).await;
        t.cmd("engine:shutdown").await;
    }
}

#[tokio::test]
async fn timeout_and_rate_limit_requeue_recover_and_release() {
    let mut t = Fixture::new(2).await;
    t.settings["fallbackApiKey"] = json!("");
    t.collect().await;
    t.cmd("filter:start").await;
    let held = t.next().await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    t.idle(0).await;
    drop(held);
    assert_eq!(t.cmd("agent:state").await["pending"], 2);
    assert!(
        timeout(Duration::from_millis(75), t.server.accept())
            .await
            .is_err()
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(5)).await;
    tokio::time::resume();
    t.next().await.respond(429, json!({})).await;
    t.idle(0).await;
    let state = t.cmd("agent:state").await;
    assert_eq!(state["pending"], 2);
    assert!(
        state["steps"]
            .to_string()
            .contains("第 1 次重连失败，8 秒后再试")
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(6)).await;
    tokio::time::resume();
    assert!(
        timeout(Duration::from_millis(75), t.server.accept())
            .await
            .is_err()
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3)).await;
    tokio::time::resume();
    t.next().await.respond(200, accept("恢复")).await;
    t.next().await.respond(200, accept("下一条")).await;
    t.idle(2).await;
    let state = t.cmd("agent:state").await;
    assert_eq!(state["pending"], 0);
    assert!(state["steps"].to_string().contains("重连成功"));
    t.cmd("engine:shutdown").await;
}

#[tokio::test]
async fn fresh_arrivals_respect_backoff_then_preempt_history() {
    let mut t = Fixture::new(2).await;
    t.settings["fallbackApiKey"] = json!("");
    t.cmd("collect:start").await;
    t.wait(|e| e["type"] == "raw" && e["total"] == 2).await;
    t.cmd("filter:start").await;
    t.next().await.respond(503, json!({})).await;
    t.idle(0).await;
    t.count.store(3, Ordering::Relaxed);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::time::resume();
    t.wait(|e| e["type"] == "raw" && e["total"] == 3).await;
    assert_eq!(t.cmd("agent:state").await["pending"], 3);
    assert!(
        timeout(Duration::from_millis(70), t.server.accept())
            .await
            .is_err()
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3)).await;
    tokio::time::resume();
    for n in [3, 2, 1] {
        let r = t.next().await;
        assert!(
            r.body["messages"][1]["content"]
                .as_str()
                .unwrap()
                .contains(&format!("第{n}条"))
        );
        r.respond(200, accept("依次处理")).await;
    }
    t.idle(3).await;
    t.cmd("engine:shutdown").await;
}

#[tokio::test]
async fn cache_clear_while_request_pending_and_shutdown_flush() {
    let mut t = Fixture::new(1).await;
    t.collect().await;
    t.cmd("filter:start").await;
    let old = t.next().await;
    assert_eq!(t.cmd("cache:clear").await["ok"], true);
    old.respond(200, accept("清空前的判定")).await;
    t.idle(1).await;
    assert_eq!(t.cmd("cache:stats").await["size"], 0);
    t.cmd("filter:start").await;
    t.next().await.respond(200, accept("清空后的判定")).await;
    t.idle(1).await;
    t.cmd("engine:shutdown").await;
    let cache = t.store.read_cache().unwrap();
    assert_eq!(cache["entries"][0][1]["title"], "清空后的判定");
    assert!(!cache.to_string().contains("清空前的判定"));
}
