//! 旧版 electron/agent/dedup.js 与 archive.js 使用同一套正文键。
//! 这里的 SHA-1 截断仅为匹配旧数据库 ID，不用于完整性验证。
use regex::Regex;
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::{
    collections::{HashMap, VecDeque},
    sync::LazyLock,
};

// JS 的 \d 只认 ASCII，\s 包含 BOM，不含 NEL。
fn pattern(source: &str) -> Regex {
    Regex::new(&source.replace(r"\s", r"[\p{White_Space}\u{feff}&&[^\u{85}]]"))
        .expect("固定去重表达式")
}

static TIME: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"[0-9]{4}[-/.年][0-9]{1,2}[-/.月][0-9]{1,2}日?|[0-9]{1,2}[-/月][0-9]{1,2}日?|[0-9]{1,2}:[0-9]{2}(?::[0-9]{2})?|刚刚|刚才|[0-9]+\s*(?:秒|分钟|分|小时|时|天)前|[0-9]+\s*(?i-u:seconds?|secs?|minutes?|mins?|hours?|days?)\s*(?i-u:ago)",
    )
});
static ENGAGEMENT: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?:阅读|阅|浏览|查看|评论|留言|回复|分享|转发|点赞|收藏)\s*[（(]?\s*[0-9.,]+\s*[wWkK万亿]?\s*[）)]?",
    )
});
static TAIL: LazyLock<Regex> =
    LazyLock::new(|| pattern("相似文章|相关阅读|推荐阅读|延伸阅读|热门推荐|猜你喜欢|为您推荐"));

fn space(c: char) -> bool {
    c == '\u{feff}' || c != '\u{85}' && c.is_whitespace()
}

pub fn has_time(text: &str) -> bool {
    TIME.is_match(text)
}

pub fn strip_tail_section(text: &str) -> String {
    let prefix = TAIL
        .find(text)
        .map_or(text, |m| &text[..m.start()])
        .trim_matches(space);
    if prefix
        .chars()
        .filter(|&c| !space(c))
        .map(char::len_utf16)
        .sum::<usize>()
        >= 12
    {
        prefix.to_owned()
    } else {
        text.to_owned()
    }
}

pub fn item_key(text: &str) -> String {
    let body = strip_tail_section(text);
    let timed = TIME.replace_all(&body, " ");
    let mut clean = ENGAGEMENT.replace_all(&timed, " ").into_owned();
    clean.retain(|c| !space(c));
    let lower = clean.to_lowercase();
    // Node 将 slice(0,100) 末尾孤立的 UTF-16 代理项编码到 UTF-8 时写作 U+FFFD。
    String::from_utf16_lossy(&lower.encode_utf16().take(100).collect::<Vec<_>>())
}

pub fn fingerprint(article: &Value) -> String {
    let s = |field: &str| article[field].as_str().unwrap_or("");
    let key = item_key(s("raw"));
    let basis = if key.is_empty() {
        format!("{}\0{}", s("title"), s("summary"))
    } else {
        key
    };
    format!("{:x}", Sha1::digest(basis.as_bytes()))[..16].to_owned()
}

#[derive(Debug)]
pub struct SeenKeys {
    max: usize,
    buckets: HashMap<Vec<u16>, VecDeque<String>>,
    order: VecDeque<Vec<u16>>,
}

fn bucket(key: &str) -> Vec<u16> {
    key.encode_utf16().take(12).collect()
}

impl SeenKeys {
    pub fn new(max: usize) -> Self {
        Self {
            max: max.max(1),
            buckets: HashMap::new(),
            order: VecDeque::new(),
        }
    }
    pub fn has(&self, key: &str) -> bool {
        self.buckets.get(&bucket(key)).is_some_and(|entries| {
            entries.iter().any(|known| {
                let (short, long) = if known.len() < key.len() {
                    (known.as_str(), key)
                } else {
                    (key, known.as_str())
                };
                short == long || long.starts_with(short) && short.encode_utf16().count() >= 16
            })
        })
    }
    pub fn add(&mut self, key: impl Into<String>) {
        let key = key.into();
        let group = bucket(&key);
        self.buckets
            .entry(group.clone())
            .or_default()
            .push_back(key);
        self.order.push_back(group);
        if self.order.len() > self.max
            && let Some(old) = self.order.pop_front()
            && let Some(entries) = self.buckets.get_mut(&old)
        {
            entries.pop_front();
            if entries.is_empty() {
                self.buckets.remove(&old);
            }
        }
    }
    pub fn len(&self) -> usize {
        self.order.len()
    }
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
}
