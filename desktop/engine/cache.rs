//! Compatible with filter-cache.json from 0.2.37. Null is a verdict, not a miss.
use indexmap::IndexMap;
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::sync::Arc;
use tokio::time::{Duration, Instant};

const CAPACITY: usize = 4000;

pub(super) fn scope(task: &str, model: &str) -> String {
    format!("{:x}", Sha1::digest(format!("{task}\0{model}")))[..12].to_owned()
}

#[derive(Default)]
pub(super) struct Cache {
    entries: Arc<IndexMap<String, Value>>,
    pub due: Option<Instant>,
}

impl Cache {
    pub fn load(data: &Value) -> Self {
        let mut cache = Self::default();
        for row in data["entries"].as_array().into_iter().flatten() {
            if let Some(pair) = row.as_array().filter(|p| p.len() == 2)
                && let Some(key) = pair[0].as_str()
                && (pair[1].is_null()
                    || ["title", "summary"]
                        .iter()
                        .any(|k| pair[1][k].as_str().is_some_and(|s| !s.trim().is_empty())))
            {
                cache.put(key.into(), pair[1].clone());
            }
        }
        cache.due = None;
        cache
    }
    pub fn get(&mut self, key: &str) -> Option<Value> {
        let index = self.entries.get_index_of(key)?;
        let entries = Arc::make_mut(&mut self.entries);
        let last = entries.len() - 1;
        entries.move_index(index, last);
        entries.get_index(last).map(|(_, value)| value.clone())
    }
    pub fn put(&mut self, key: String, value: Value) {
        let entries = Arc::make_mut(&mut self.entries);
        entries.shift_remove(&key);
        entries.insert(key, value);
        if entries.len() > CAPACITY {
            entries.shift_remove_index(0);
        }
        self.due
            .get_or_insert_with(|| Instant::now() + Duration::from_secs(2));
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    /// The actor awaits disk completion before the next mutation. Share the
    /// immutable view until then instead of cloning thousands of JSON trees.
    pub fn snapshot(&self) -> Arc<IndexMap<String, Value>> {
        Arc::clone(&self.entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Store;
    use serde_json::json;
    #[test]
    fn legacy_scope_negative_verdict_and_lru() {
        // node:crypto SHA-1 of "主题\0模型" from filter-cache.js
        assert_eq!(scope("主题", "模型"), "93203bbe0437");
        let mut c =
            Cache::load(&json!({"entries":[["a",null],["bad",{}],["b",{"title":"旧判定"}]]}));
        assert_eq!(c.get("a"), Some(Value::Null));
        assert_eq!(c.get("bad"), None);
        for i in 0..3999 {
            c.put(i.to_string(), Value::Null);
        }
        assert_eq!(c.len(), 4000);
        assert_eq!(c.get("b"), None);
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("data"), dir.path().join("backup"));
        let snapshot = c.snapshot();
        assert!(Arc::ptr_eq(&snapshot, &c.entries));
        c.put("later".to_string(), json!({"title":"快照之后的记录"}));
        assert_eq!(c.get("a"), None);
        store.save_verdicts(&snapshot).unwrap();
        let restored = store.read_cache().unwrap();
        let expected = json!({"entries":snapshot.iter().collect::<Vec<_>>()});
        assert_eq!(restored, expected);
        let mut loaded = Cache::load(&restored);
        assert_eq!(loaded.len(), CAPACITY);
        assert_eq!(loaded.get("a"), Some(Value::Null));
        assert_eq!(loaded.get("later"), None);
    }

    /// Compare two representations on the same disk. Timings include the
    /// existing temporary file, sync and atomic replacement, not network I/O.
    #[test]
    #[ignore = "run with --release --lib -- --ignored --nocapture --test-threads=1"]
    fn compare_cache_checkpoints() {
        use std::time::Instant as Clock;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("data"), dir.path().join("backup"));
        let path = store.root().join("filter-cache.json");
        let mut cache = Cache::default();
        for n in 1..=CAPACITY {
            let key = format!("测试主题:{n}{}", "临时消息的指纹".repeat(7));
            let verdict = if n % 10 == 0 {
                Value::Null
            } else {
                json!({"title":format!("资料 {n}"),"summary":"归档对照".repeat(16),
                       "time":"10:59","source":"示例","match":"符合条件"})
            };
            cache.put(key, verdict);
            if ![250, 1000, CAPACITY].contains(&n) {
                continue;
            }
            let before = || {
                let payload = json!({"entries":cache.entries.iter().collect::<Vec<_>>()});
                store.save_cache(&payload).unwrap();
            };
            let after = || {
                store.save_verdicts(&cache.snapshot()).unwrap();
            };
            before();
            let expected = store.read_cache().unwrap();
            let previous_bytes = path.metadata().unwrap().len();
            after();
            let current_bytes = path.metadata().unwrap().len();
            assert_eq!(store.read_cache().unwrap(), expected);
            let mut ms = [Vec::with_capacity(17), Vec::with_capacity(17)];
            for i in 0..17 {
                for j in [i % 2, 1 - i % 2] {
                    let start = Clock::now();
                    if j == 0 {
                        before()
                    } else {
                        after()
                    }
                    ms[j].push(start.elapsed().as_secs_f64() * 1000.);
                }
            }
            for times in &mut ms {
                times.sort_unstable_by(f64::total_cmp);
            }
            assert_eq!(store.read_cache().unwrap(), expected);
            println!(
                "{n} rows, {previous_bytes} -> {current_bytes} bytes, median {:.3} -> {:.3} ms",
                ms[0][8], ms[1][8]
            );
        }
    }
}
