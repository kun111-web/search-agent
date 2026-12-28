//! Protocol and transport. Never include URLs, returned text or reqwest errors in diagnostics.
use reqwest::{Client, Url, redirect::Policy};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;
use zeroize::Zeroizing;

const TIMEOUT: Duration = Duration::from_secs(60);
const RECHECK: Duration = Duration::from_secs(300);
const BODY_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Network,
    Rate,
    Auth,
    Model,
    Response,
}

#[derive(Debug)]
pub(super) struct Failure {
    pub kind: Kind,
    pub message: String,
}

impl Failure {
    fn new(kind: Kind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
    pub fn response(message: &str) -> Self {
        Self::new(Kind::Response, message)
    }
    fn from_http(status: u16) -> Self {
        let kind = match status {
            401 | 403 => Kind::Auth,
            429 => Kind::Rate,
            500..=599 => Kind::Network,
            _ => Kind::Model,
        };
        Self::new(kind, format!("模型请求失败（HTTP {status}）"))
    }
    fn network(error: reqwest::Error) -> Self {
        if error.is_builder() {
            return Self::new(Kind::Model, "接口地址或请求配置无效");
        }
        Self::new(
            Kind::Network,
            if error.is_timeout() {
                "模型请求超时（60 秒）"
            } else {
                "无法连接模型接口或响应传输中断"
            },
        )
    }
}

pub(super) struct Reply {
    pub data: Value,
    pub usage: String,
}

struct Config {
    name: String,
    key: Zeroizing<String>,
    base: String,
    responses: bool,
    role: &'static str,
}

impl Config {
    fn read(settings: &Value, fallback: bool) -> Self {
        let field = |main: &str, other: &str| {
            settings[if fallback { other } else { main }]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_owned()
        };
        Self {
            name: field("model", "fallbackModel"),
            key: Zeroizing::new(field("apiKey", "fallbackApiKey")),
            base: field("baseUrl", "fallbackBaseUrl"),
            responses: field("apiFormat", "fallbackApiFormat") == "responses",
            role: if fallback {
                "备用模型"
            } else {
                "主模型"
            },
        }
    }
    fn usable(&self) -> bool {
        !self.key.is_empty() && !self.name.is_empty() && !self.base.is_empty()
    }

    fn endpoint(&self) -> Result<Url, Failure> {
        let invalid = || Failure::new(Kind::Model, "请填写有效的 HTTP(S) 接口地址");
        let mut url = Url::parse(&self.base).map_err(|_| invalid())?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(invalid());
        }
        let path = url.path().trim_end_matches('/');
        let prefix = path
            .strip_suffix("/chat/completions")
            .or_else(|| path.strip_suffix("/responses"))
            .unwrap_or(path);
        let suffix = if self.responses {
            "/responses"
        } else {
            "/chat/completions"
        };
        url.set_path(&format!("{prefix}{suffix}"));
        url.set_fragment(None);
        Ok(url)
    }

    fn body(&self, system: &str, user: &str) -> Value {
        let input = json!({"role":"user","content":user});
        if self.responses {
            json!({"model":self.name,"instructions":system,"input":[input],"temperature":0.2,
                "text":{"format":{"type":"json_object"}},"store":false})
        } else {
            json!({"model":self.name,"temperature":0.2,"messages":[{"role":"system","content":system},input],
                "response_format":{"type":"json_object"},"thinking":{"type":"disabled"}})
        }
    }

    async fn complete(&self, client: &Client, system: &str, user: &str) -> Result<Reply, Failure> {
        if !self.usable() {
            return Err(Failure::new(
                Kind::Auth,
                "请先填写接口地址、模型名称和 API Key",
            ));
        }
        let mut response = client
            .post(self.endpoint()?)
            .bearer_auth(self.key.as_str())
            .json(&self.body(system, user))
            .send()
            .await
            .map_err(Failure::network)?;
        if !response.status().is_success() {
            return Err(Failure::from_http(response.status().as_u16()));
        }
        let mut buf = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(Failure::network)? {
            if buf.len() + chunk.len() > BODY_LIMIT {
                return Err(Failure::response("模型响应过大，请减少每批条数"));
            }
            buf.extend_from_slice(&chunk);
        }
        // HTML gateways and truncated envelopes are transport faults; a bad model answer is not.
        let payload: Value = serde_json::from_slice(&buf)
            .map_err(|_| Failure::new(Kind::Network, "模型响应未读完整或网关未返回 JSON"))?;
        decode(&payload, self.responses)
    }
}

fn object(text: &str) -> Option<Value> {
    let mut source = text.trim();
    if let Some((_, after)) = source.split_once("```")
        && let Some((fenced, _)) = after.split_once("```")
    {
        source = fenced.trim();
        if source
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case("json"))
        {
            source = source[4..].trim();
        }
    }
    if let Ok(v) = serde_json::from_str::<Value>(source) {
        return v.is_object().then_some(v);
    }
    // Legacy services sometimes wrap JSON in explanatory prose. Never unpack an array as an object.
    if source.starts_with('[') {
        return None;
    }
    let candidate = source.get(source.find('{')?..=source.rfind('}')?)?;
    serde_json::from_str(candidate).ok()
}

fn decode(payload: &Value, responses: bool) -> Result<Reply, Failure> {
    let choice = &payload["choices"][0];
    if choice["finish_reason"] == "length" || payload["status"] == "incomplete" {
        return Err(Failure::response(
            "接口已连接，但输出未完成或被截断，请减少每批条数",
        ));
    }
    let outputs = payload["output"].as_array().into_iter().flatten();
    let parts = outputs
        .clone()
        .flat_map(|item| item["content"].as_array().into_iter().flatten());
    if choice["finish_reason"] == "content_filter"
        || choice["message"]["refusal"]
            .as_str()
            .is_some_and(|r| !r.is_empty())
        || parts.clone().any(|part| part["type"] == "refusal")
    {
        return Err(Failure::response("接口已连接，但模型拒绝回答或内容被过滤"));
    }
    let text = if responses {
        payload["output_text"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                parts
                    .filter(|part| part["type"] == "output_text")
                    .filter_map(|part| part["text"].as_str())
                    .collect()
            })
    } else {
        choice["message"]["content"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    if text.trim().is_empty() {
        let reasoning = choice["message"]["reasoning_content"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
            || outputs.clone().any(|item| item["type"] == "reasoning");
        return Err(Failure::response(if reasoning {
            "接口已连接，但只返回了思考内容，没有正文"
        } else {
            "接口已连接，但没有返回正文，请检查接口格式"
        }));
    }
    let data =
        object(&text).ok_or_else(|| Failure::response("接口已连接，但正文不是有效的 JSON 对象"))?;
    Ok(Reply {
        data,
        usage: usage(&payload["usage"]),
    })
}

fn usage(v: &Value) -> String {
    let count = |paths: &[&str]| {
        paths
            .iter()
            .filter_map(|path| v.pointer(path))
            .find_map(|n| n.as_u64().or_else(|| n.as_str()?.parse().ok()))
            .unwrap_or_default()
    };
    let total = count(&["/prompt_tokens", "/input_tokens"])
        .saturating_add(count(&["/completion_tokens", "/output_tokens"]));
    let cached = count(&[
        "/prompt_cache_hit_tokens",
        "/prompt_tokens_details/cached_tokens",
        "/input_tokens_details/cached_tokens",
    ]);
    match (total, cached) {
        (0, _) => String::new(),
        (_, 0) => format!("{total} token"),
        _ => format!("{total} token（前缀缓存 {cached}）"),
    }
}

pub(super) fn client() -> Result<Client, String> {
    Client::builder()
        .timeout(TIMEOUT)
        .redirect(Policy::none())
        .build()
        .map_err(|_| "无法初始化模型连接".into())
}

#[derive(Clone, Default)]
pub(super) struct Pool {
    candidates: Arc<[Config]>,
    index: usize,
    demoted_at: Option<Instant>,
}

impl Pool {
    pub fn new(settings: &Value) -> Self {
        let candidates = [Config::read(settings, false), Config::read(settings, true)]
            .into_iter()
            .filter(Config::usable)
            .collect();
        Self {
            candidates,
            ..Self::default()
        }
    }
    pub fn preferred(&self) -> &str {
        self.candidates
            .get(self.index)
            .map(|m| m.name.as_str())
            .unwrap_or_default()
    }
    pub fn restore(&mut self) -> bool {
        if self.demoted_at.is_some_and(|at| at.elapsed() >= RECHECK) {
            self.index = 0;
            self.demoted_at = None;
            return true;
        }
        false
    }
    pub async fn complete(
        &mut self,
        client: &Client,
        system: &str,
        user: &str,
        notes: &mut Vec<String>,
    ) -> Result<Reply, Failure> {
        let mut last = Failure::new(Kind::Auth, "请先填写接口地址、模型名称和 API Key");
        for offset in 0..self.candidates.len() {
            let position = (self.index + offset) % self.candidates.len();
            let model = &self.candidates[position];
            match model.complete(client, system, user).await {
                Ok(reply) => {
                    if position != self.index {
                        self.index = position;
                        self.demoted_at = (position != 0).then(Instant::now);
                        notes.push(format!("改用{} {}", model.role, model.name));
                    }
                    return Ok(reply);
                }
                Err(error) if error.kind == Kind::Response => return Err(error),
                Err(error) => {
                    if offset == 0 && self.candidates.len() > 1 {
                        notes.push(format!(
                            "{} {} 不通：{}",
                            model.role, model.name, error.message
                        ));
                    }
                    last = error;
                }
            }
        }
        Err(last)
    }
}

async fn probe(config: &Config, client: &Client) -> Value {
    let result = config
        .complete(
            client,
            "只返回一个合法 JSON 对象，不要解释，不要使用 Markdown。",
            r#"这是连接和 JSON 输出测试，请准确返回：{"ok":true}"#,
        )
        .await
        .and_then(|reply| {
            if reply.data["ok"] == true {
                Ok(())
            } else {
                Err(Failure::response(
                    r#"接口已连接，但 JSON 校验失败，预期返回 {"ok":true}"#,
                ))
            }
        });
    match result {
        Ok(()) => json!({"ok":true,"model":config.name}),
        Err(f) => {
            json!({"ok":false,"model":config.name,"kind":format!("{:?}",f.kind).to_lowercase(),"message":f.message})
        }
    }
}
pub(super) async fn test(settings: &Value) -> Result<Value, String> {
    let client = client()?;
    let primary = Config::read(settings, false);
    let backup = Config::read(settings, true);
    let (main, fallback) = tokio::join!(probe(&primary, &client), async {
        if backup.key.is_empty() {
            Value::Null
        } else {
            probe(&backup, &client).await
        }
    });
    Ok(json!({"ok":main["ok"],"main":main,"fallback":fallback}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn cooldown_selects_primary_at_five_minutes() {
        let mut pool = Pool::new(
            &json!({"baseUrl":"http://127.0.0.1/","apiKey":"stub","model":"main",
            "fallbackBaseUrl":"http://127.0.0.1/","fallbackApiKey":"stub","fallbackModel":"second"}),
        );
        pool.index = 1;
        pool.demoted_at = Some(Instant::now());
        tokio::time::advance(Duration::from_secs(299)).await;
        assert!(!pool.restore());
        assert_eq!(pool.preferred(), "second");
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(pool.restore());
        assert_eq!(pool.preferred(), "main");
        assert!(!pool.restore());
    }

    #[test]
    fn config_selection_endpoint_safety_and_usage() {
        for v in [
            json!({}),
            json!({"apiKey":"test"}),
            json!({"apiKey":"test","model":"   ","baseUrl":"a"}),
        ] {
            assert_eq!(Pool::new(&v).preferred(), "");
        }
        for base in [
            "file:///C:/test",
            "javascript:alert(1)",
            "https://user:password@example.invalid",
            "bad",
        ] {
            assert!(
                Config::read(&json!({"baseUrl":base}), false)
                    .endpoint()
                    .is_err()
            );
        }
        let cfg = Config::read(
            &json!({"baseUrl":"https://example.invalid/v1/responses/?x=1","apiFormat":"responses"}),
            false,
        );
        assert_eq!(
            cfg.endpoint().unwrap().as_str(),
            "https://example.invalid/v1/responses?x=1"
        );
        assert_eq!(usage(&Value::Null), "");
        assert_eq!(
            usage(
                &json!({"prompt_tokens":12,"completion_tokens":8,"prompt_tokens_details":{"cached_tokens":4}})
            ),
            "20 token（前缀缓存 4）"
        );
    }
}
