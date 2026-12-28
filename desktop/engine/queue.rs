use super::model::Kind;
use serde::Serialize;
use std::{cmp::Reverse, collections::HashMap, time::Duration};
use tokio::time::Instant;

#[derive(Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Item {
    pub text: String,
    pub key: String,
    pub ts: u64,
    pub arrival: u64,
    pub origin: String,
    pub origin_id: String,
    pub origin_url: String,
    #[serde(skip)]
    pub time: String,
}

pub(super) struct Batch {
    pub items: Vec<Item>,
    live: bool,
}

#[derive(Default)]
pub(super) struct Queue {
    pub collected: Vec<Item>,
    pending: Vec<Item>,
    backlog: Vec<Item>,
    last_origin: String,
}

fn trim(items: &mut Vec<Item>, limit: usize) -> usize {
    items.sort_by_key(|i| Reverse((i.ts, i.arrival)));
    cap_per_source(items, limit, |i| &i.origin_id)
}

/// Input is in display order. Copy only distinct source IDs, not one string
/// per entry on every update of an already full 600-item list.
pub(super) fn cap_per_source<T>(
    items: &mut Vec<T>,
    limit: usize,
    source: impl Fn(&T) -> &str,
) -> usize {
    if items.len() <= limit {
        return 0;
    }
    let mut counts: HashMap<String, usize> = HashMap::with_capacity(2);
    let before = items.len();
    items.retain(|i| {
        let id = source(i);
        if let Some(count) = counts.get_mut(id) {
            *count += 1;
            *count <= limit
        } else {
            counts.insert(id.to_owned(), 1);
            limit != 0
        }
    });
    before - items.len()
}

impl Queue {
    pub fn len(&self) -> usize {
        self.pending.len() + self.backlog.len()
    }
    pub fn add(&mut self, items: Vec<Item>) -> usize {
        self.collected.extend_from_slice(&items);
        trim(&mut self.collected, 300);
        self.pending.extend(items);
        trim(&mut self.pending, 200)
    }
    pub fn rescreen(&mut self) {
        self.pending.clear();
        self.backlog.clone_from(&self.collected);
    }
    pub fn take(&mut self, limit: usize) -> Option<Batch> {
        let live = !self.pending.is_empty();
        let q = if live {
            &mut self.pending
        } else {
            &mut self.backlog
        };
        let first = q.first()?;
        // At most two origins. Prefer the other source when both have data.
        self.last_origin = q
            .iter()
            .find(|i| i.origin_id != self.last_origin)
            .unwrap_or(first)
            .origin_id
            .clone();
        let mut items = Vec::new();
        q.retain_mut(|entry| {
            if items.len() < limit && entry.origin_id == self.last_origin {
                items.push(std::mem::take(entry));
                false
            } else {
                true
            }
        });
        Some(Batch { items, live })
    }
    pub fn requeue(&mut self, batch: Batch) -> usize {
        if batch.live {
            self.pending.extend(batch.items);
            trim(&mut self.pending, 200)
        } else {
            self.backlog.splice(..0, batch.items);
            0
        }
    }
}

#[derive(Default)]
pub(super) struct Retry {
    pub network: u64,
    response: u64,
    config: u64,
    pub due: Option<Instant>,
}
impl Retry {
    /// Return None when the configuration or response failure limit is reached.
    pub fn fail(&mut self, kind: Kind) -> Option<u64> {
        let tries = match kind {
            Kind::Network | Kind::Rate => {
                self.network += 1;
                self.network
            }
            Kind::Response => {
                self.response += 1;
                if self.response >= 6 {
                    return None;
                }
                self.response
            }
            Kind::Auth | Kind::Model => {
                self.config += 1;
                if self.config >= 3 {
                    return None;
                }
                self.config + self.response
            }
        };
        let seconds = (tries * 4).min(60);
        self.due = Some(Instant::now() + Duration::from_secs(seconds));
        Some(seconds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_time_order_and_independent_limits_for_mixed_updates() {
        use crate::engine::limit_articles;
        use serde_json::json;
        let messages: Vec<_> = (0..1900_u64)
            .map(|n| {
                json!({"originId":if n % 3 == 2 {"b"} else {"a"},
                      "ts":(37 * n) % 91,"arrival":n % 5,"title":n})
            })
            .collect();
        for limit in [0, 1, 60, 300] {
            let mut all = messages.clone();
            all.sort_by_key(|v| Reverse((v["ts"].as_u64(), v["arrival"].as_u64())));
            let (mut a, mut b) = (0, 0);
            all.retain(|row| {
                let count = if row["originId"] == "a" {
                    &mut a
                } else {
                    &mut b
                };
                *count += 1;
                *count <= limit
            });
            let mut incremental = Vec::new();
            for next in messages.chunks(17) {
                incremental.extend_from_slice(next);
                limit_articles(&mut incremental, limit);
            }
            assert_eq!(incremental, all);
        }
    }
    fn batch(id: &str, n: u64) -> Vec<Item> {
        (1..=n)
            .map(|ts| Item {
                origin_id: id.into(),
                ts,
                ..Item::default()
            })
            .collect()
    }
    #[test]
    fn requeue_limits_each_source_and_prioritizes_new_items() {
        let mut q = Queue::default();
        assert_eq!(q.add(batch("a", 200)), 0);
        assert_eq!(q.add(batch("b", 200)), 0);
        let a = q.take(8).unwrap();
        assert!(a.items.iter().all(|i| i.origin_id == "a"));
        assert_eq!(q.requeue(a), 0);
        assert_eq!(q.len(), 400);
        let b = q.take(8).unwrap();
        assert!(b.items.iter().all(|i| i.origin_id == "b"));
        q.add(batch("b", 1));
        assert_eq!(q.requeue(b), 1);
        assert_eq!(q.pending.iter().filter(|i| i.origin_id == "a").count(), 200);
        assert_eq!(q.len(), 400);
        q.add(batch("a", 250));
        q.rescreen();
        assert_eq!(q.len(), 501);
        let backlog = q.take(12).unwrap();
        assert_eq!(backlog.items[0].ts, 250);
        assert_eq!(q.requeue(backlog), 0);
        q.add(batch("b", 1));
        let live = q.take(32).unwrap();
        assert!(live.live);
        assert_eq!(live.items.len(), 1);
        assert_eq!(q.len(), 501);
    }
    #[test]
    fn independent_failure_limits_and_linear_cap() {
        let mut retry = Retry::default();
        for i in 1..=25 {
            assert_eq!(retry.fail(Kind::Network), Some((4 * i).min(60)));
        }
        assert_eq!(retry.fail(Kind::Rate), Some(60));
        for i in 1..=5 {
            assert_eq!(retry.fail(Kind::Response), Some(4 * i));
        }
        assert!(retry.fail(Kind::Response).is_none());
        assert!(retry.fail(Kind::Auth).is_some());
        assert!(retry.fail(Kind::Model).is_some());
        assert!(retry.fail(Kind::Auth).is_none());
    }
}
