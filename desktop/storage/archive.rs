use super::{
    Result, Store,
    dedup::{SeenKeys, fingerprint, item_key},
    files, legacy,
};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::LazyLock,
    time::SystemTime,
};

pub(super) fn today() -> String {
    Local::now().format("%Y-%m-%d").to_string()
}
pub(super) fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(super) fn date_ok(date: &str) -> bool {
    date.len() == 10
        && date.as_bytes().iter().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
        && NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok()
}
fn check_date(date: &str) -> Result<()> {
    if !date_ok(date) {
        return Err("归档日期无效".into());
    }
    Ok(())
}

pub(super) fn saved_ms(v: &Value) -> i64 {
    let s = v.as_str().unwrap_or("");
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return d.timestamp_millis();
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(t) = NaiveDateTime::parse_from_str(s, fmt)
            && let Some(d) = Local.from_local_datetime(&t).earliest()
        {
            return d.timestamp_millis();
        }
    }
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d")
        && let Some(t) = d.and_hms_opt(0, 0, 0)
    {
        return t.and_utc().timestamp_millis();
    }
    0
}

fn timestamp(v: &Value) -> i64 {
    v.as_i64()
        .or_else(|| v.as_str()?.parse().ok())
        .unwrap_or_else(|| v.as_f64().unwrap_or(0.) as i64)
}

fn restore(item: &mut Value, date: &str) {
    if timestamp(&item["ts"]) > 0 {
        return;
    }
    static CLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"([0-9]{1,2}):([0-9]{2})(?::([0-9]{2}))?").expect("固定时间表达式")
    });
    let Some(clock) = CLOCK.captures(item["time"].as_str().unwrap_or("")) else {
        return;
    };
    let parse = |i: usize| {
        clock
            .get(i)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .unwrap_or(0)
    };
    let Some(t) = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(parse(1), parse(2), parse(3)))
        .and_then(|t| Local.from_local_datetime(&t).earliest())
    else {
        return;
    };
    let mut ms = t.timestamp_millis();
    let saved = saved_ms(&item["savedAt"]);
    if saved != 0 && ms > saved + 21_600_000 {
        ms -= 86_400_000;
    }
    item["ts"] = json!(ms);
}

fn stamp(item: &Value) -> i64 {
    let ts = timestamp(&item["ts"]);
    if ts == 0 {
        saved_ms(&item["savedAt"])
    } else {
        ts
    }
}

#[derive(PartialEq, Eq, Clone)]
struct FileStamp {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
}
fn file_stamp(path: &Path) -> Result<Option<FileStamp>> {
    if !files::exists(path)? {
        return Ok(None);
    }
    let m = path.metadata().map_err(files::error)?;
    stamp_from_metadata(path, &m).map(Some)
}

fn stamp_from_metadata(path: &Path, m: &fs::Metadata) -> Result<FileStamp> {
    files::check_metadata(m)?;
    if !m.is_file() {
        return Err("目标文件不是普通文件".into());
    }
    Ok(FileStamp {
        path: path.to_owned(),
        size: m.len(),
        modified: m.modified().map_err(files::error)?,
        created: m.created().ok(),
    })
}

fn active(root: &Path, date: &str) -> Result<Option<FileStamp>> {
    check_date(date)?;
    let dir = root.join("archive");
    if let Some(f) = file_stamp(&dir.join(format!("{date}.jsonl")))? {
        return Ok(Some(f));
    }
    file_stamp(&dir.join(format!("{date}.json")))
}

#[derive(Default)]
pub(super) struct Cache {
    overview: HashMap<String, (FileStamp, Value)>,
    hot: Option<Hot<HashSet<String>>>,
    pool: Option<Hot<SeenKeys>>,
    page: Option<(FileStamp, Day)>,
}
struct Hot<K> {
    stamp: FileStamp,
    keys: K,
    count: usize,
    needs_newline: bool,
}

#[derive(Default)]
pub(super) struct Day {
    pub items: Vec<Value>,
    pub invalid: usize,
    pub repaired: usize,
    broken_json: bool,
    bad_lines: Vec<Vec<u8>>,
    preserved_lines: HashMap<String, Vec<u8>>,
    needs_newline: bool,
}

// 重建去重表时一次查明尾行边界，后续每批追加无需再次读盘。外部修改、文件切换或
// 写入失败时整个热缓存一起失效，下次从最后的实际内容重新计算。
fn lines(path: &Path, mut apply: impl FnMut(&[u8])) -> Result<bool> {
    let mut reader = BufReader::with_capacity(64 * 1024, files::read(path)?);
    let mut buf = Vec::new();
    let mut needs_newline = false;
    while reader.read_until(b'\n', &mut buf).map_err(files::error)? > 0 {
        needs_newline = buf.last() != Some(&b'\n');
        if !buf.iter().all(u8::is_ascii_whitespace) {
            apply(&buf);
        }
        buf.clear();
    }
    Ok(needs_newline)
}

pub(super) fn scan(path: &Path, date: &str) -> Result<Day> {
    let mut day = Day::default();
    let mut originals = Vec::new();
    if path.extension().is_some_and(|s| s == "jsonl") {
        day.needs_newline = lines(path, |buf| {
            match legacy::parse(buf).filter(|(value, _)| value.is_object()) {
                Some((item, repaired)) => {
                    day.repaired += repaired;
                    if repaired > 0 {
                        originals.push((day.items.len(), buf.to_vec()));
                    }
                    day.items.push(item)
                }
                None => {
                    day.invalid += 1;
                    day.bad_lines.push(buf.to_vec());
                }
            }
        })?;
    } else {
        let (mut obj, repaired) = files::get(path)?
            .as_deref()
            .and_then(legacy::parse)
            .unwrap_or((Value::Null, 0));
        day.repaired = repaired;
        if let Some(items) = obj.get_mut("items").and_then(Value::as_array_mut) {
            for item in items.drain(..) {
                if item.is_object() {
                    day.items.push(item)
                } else {
                    day.invalid += 1;
                    day.broken_json = true;
                }
            }
        } else {
            day.invalid = 1;
            day.broken_json = true;
        }
    }
    let mut ids = HashSet::with_capacity(day.items.len());
    for (index, item) in day.items.iter_mut().enumerate() {
        restore(item, date);
        let old = item["id"].as_str().unwrap_or("");
        if old.is_empty() || !ids.insert(old.to_owned()) {
            let key = fingerprint(item);
            let mut id = key.clone();
            let mut n = index;
            while !ids.insert(id.clone()) {
                n += 1;
                id = format!("{key}-{n}");
            }
            item["id"] = json!(id);
        }
    }
    for (idx, bytes) in originals {
        if let Some(id) = day.items[idx]["id"].as_str() {
            day.preserved_lines.insert(id.to_owned(), bytes);
        }
    }
    day.items.sort_by_cached_key(|item| Reverse(stamp(item)));
    Ok(day)
}

pub(super) fn day(root: &Path, date: &str) -> Result<Day> {
    let Some(file) = active(root, date)? else {
        return Ok(Day::default());
    };
    scan(&file.path, date)
}

pub(super) fn scan_pool(path: &Path, mut visit: impl FnMut(&str)) -> Result<(usize, usize, bool)> {
    // 旧 key 在第 100 个 UTF-16 码元处可能是孤立代理项。只解析原文，再按原算法计算。
    #[derive(Deserialize)]
    struct Raw {
        text: String,
    }
    let (mut count, mut invalid) = (0, 0);
    let needs_newline = lines(path, |buf| {
        match serde_json::from_slice::<Raw>(buf.strip_prefix(b"\xef\xbb\xbf").unwrap_or(buf)) {
            Ok(item) if !item.text.is_empty() => {
                count += 1;
                visit(&item.text);
            }
            _ => invalid += 1,
        }
    })?;
    Ok((count, invalid, needs_newline))
}

fn indexed(root: &Path, dir: &str) -> Result<BTreeMap<String, FileStamp>> {
    let mut paths = BTreeMap::new();
    let dir = root.join(dir);
    if !files::exists(&dir)? {
        return Ok(paths);
    }
    for entry in fs::read_dir(dir).map_err(files::error)? {
        let entry = entry.map_err(files::error)?;
        let path = entry.path();
        let Some(date) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| date_ok(s))
        else {
            continue;
        };
        let ext = path.extension().and_then(|s| s.to_str());
        if ext == Some("jsonl") || ext == Some("json") && !paths.contains_key(date) {
            // Windows 的目录项已含长度和修改时间，缓存命中时无需再次打开所有历史文件。
            let info = stamp_from_metadata(&path, &entry.metadata().map_err(files::error)?)?;
            paths.insert(date.to_owned(), info);
        }
    }
    Ok(paths)
}

// 概览只需数量和最新条目的入库时间。JSONL 逐行提取排序字段，避免为所有历史
// 正文分配内存和计算旧指纹；旧 JSON、异常转义和缺失时间戳复用完整读取语义。
fn overview(path: &Path, date: &str) -> Result<Value> {
    if path.extension().is_some_and(|ext| ext == "json") {
        let d = scan(path, date)?;
        let latest = d
            .items
            .first()
            .and_then(|v| v["savedAt"].as_str())
            .unwrap_or("");
        return Ok(json!({"date":date,"count":d.items.len(),"latest":latest,"skipped":d.invalid}));
    }
    #[derive(Deserialize, Default)]
    #[serde(default, rename_all = "camelCase")]
    struct Header {
        ts: Value,
        saved_at: Value,
    }
    let mut newest = None;
    let mut latest = Value::Null;
    let (mut count, mut invalid) = (0usize, 0usize);
    lines(path, |bytes| {
        let line = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        let quick = std::str::from_utf8(line)
            .ok()
            .filter(|s| s.trim_start().starts_with('{') && !s.contains("\\u"))
            .and_then(|s| serde_json::from_str::<Header>(s).ok())
            .filter(|h| timestamp(&h.ts) > 0);
        let (ms, saved) = if let Some(h) = quick {
            (timestamp(&h.ts), h.saved_at)
        } else if let Some((mut item, _)) =
            legacy::parse(line).filter(|(value, _)| value.is_object())
        {
            restore(&mut item, date);
            (stamp(&item), item["savedAt"].take())
        } else {
            invalid += 1;
            return;
        };
        count += 1;
        if newest.is_none_or(|n| ms > n) {
            newest = Some(ms);
            latest = saved;
        }
    })?;
    Ok(json!({"date":date,"count":count,"latest":latest.as_str().unwrap_or(""),"skipped":invalid}))
}

pub(super) fn list(root: &Path, cache: &mut Cache) -> Result<Vec<Value>> {
    let paths = indexed(root, "archive")?;
    cache.overview.retain(|date, _| paths.contains_key(date));
    let mut days = vec![];
    for (date, m) in paths.into_iter().rev() {
        let meta = if let Some((previous, info)) = cache.overview.get(&date)
            && *previous == m
        {
            info.clone()
        } else {
            let info = overview(&m.path, &date)?;
            cache.overview.insert(date, (m, info.clone()));
            info
        };
        if meta["count"] != 0 {
            days.push(meta)
        }
    }
    Ok(days)
}

fn encode(items: &[Value]) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    for item in items {
        serde_json::to_writer(&mut buf, item).map_err(|_| "条目序列化失败")?;
        buf.push(b'\n');
    }
    if buf.is_empty() {
        buf.push(b'\n')
    }
    Ok(buf)
}

fn append(path: &Path, items: &[Value], needs_newline: bool) -> Result<()> {
    let mut opts = OpenOptions::new();
    opts.append(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_WRITE_THROUGH;
        // 一批一次写透。保留系统缓冲以支持 JSONL 的非扇区对齐长度。
        opts.custom_flags(FILE_FLAG_WRITE_THROUGH);
    }
    let mut file = files::open(path, &mut opts)?;
    let mut data = encode(items)?;
    if needs_newline {
        data.insert(0, b'\n');
    }
    #[cfg(windows)]
    file.write_all(&data).map_err(files::error)?;
    #[cfg(not(windows))]
    {
        let original = file.metadata().map_err(files::error)?.len();
        if let Err(err) = file.write_all(&data).and_then(|_| file.sync_data()) {
            // JSONL batches must not leave a partial tail after a short write.
            if file
                .set_len(original)
                .and_then(|_| file.sync_data())
                .is_err()
            {
                return Err(format!(
                    "{}。未能回退追加内容，请检查末行",
                    files::error(err)
                ));
            }
            return Err(files::error(err));
        }
    }
    Ok(())
}

fn persist(
    root: &Path,
    date: &str,
    old: &[Value],
    added: &[Value],
    needs_newline: bool,
) -> Result<()> {
    let path = root.join("archive").join(format!("{date}.jsonl"));
    if files::exists(&path)? {
        return append(&path, added, needs_newline);
    }
    let legacy = path.with_extension("json");
    let migrated = path.with_extension("json.migrated");
    files::atomic(&path, |file| {
        if !old.is_empty() {
            file.write_all(&encode(old)?).map_err(files::error)?;
        }
        file.write_all(&encode(added)?).map_err(files::error)
    })?;
    if files::exists(&legacy)? && !files::exists(&migrated)? {
        // JSONL 已完整同步，即使旧文件被占用，也始终优先读新快照。
        let _ = fs::rename(legacy, migrated);
    }
    Ok(())
}

fn save(root: &Path, cache: &mut Cache, articles: &[Value], requirement: &str) -> Result {
    let date = today();
    let active = active(root, &date)?;
    let mut old = vec![];
    let (mut known, total, needs_newline) = match cache.hot.take() {
        Some(h) if active.as_ref() == Some(&h.stamp) => (h.keys, h.count, h.needs_newline),
        _ => {
            let mut needs_newline = false;
            if let Some(m) = active {
                let data = scan(&m.path, &date)?;
                if data.broken_json {
                    return Err("当天旧 JSON 格式损坏，已保留原件，请先修复或恢复备份".into());
                }
                old = data.items;
                needs_newline = data.needs_newline;
            }
            (
                old.iter().map(fingerprint).collect(),
                old.len(),
                needs_newline,
            )
        }
    };
    let mut added = vec![];
    let saved = now();
    for a in articles {
        let s = |k: &str| a[k].as_str().unwrap_or("").trim();
        if s("title").is_empty() && s("summary").is_empty() {
            continue;
        }
        let id = fingerprint(a);
        if !known.insert(id.clone()) {
            continue;
        }
        let url = if s("originUrl").is_empty() {
            s("pageUrl")
        } else {
            s("originUrl")
        };
        added.push(
            json!({"id":id,"title":s("title"),"summary":s("summary"),"time":s("time"),
            "match":s("match"),"source":s("source"),"raw":s("raw"),"requirement":requirement.trim(),
            "origin":s("origin"),"pageUrl":url,"ts":timestamp(&a["ts"]),"savedAt":saved}),
        );
    }
    if !added.is_empty() {
        persist(root, &date, &old, &added, needs_newline)?;
        cache.overview.remove(&date);
        cache.page = None;
    }
    let total = total + added.len();
    if let Some(m) = file_stamp(&root.join("archive").join(format!("{date}.jsonl")))? {
        cache.hot = Some(Hot {
            stamp: m,
            keys: known,
            count: total,
            needs_newline: added.is_empty() && needs_newline,
        });
    }
    Ok(json!({"date":date,"added":added.len(),"total":total}))
}

fn save_pool(root: &Path, cache: &mut Cache, items: &[Value]) -> Result {
    let date = today();
    let path = root.join("pool").join(format!("{date}.jsonl"));
    let current = file_stamp(&path)?;
    let (mut keys, count, needs_newline) = match cache.pool.take() {
        Some(h) if current.as_ref() == Some(&h.stamp) => (h.keys, h.count, h.needs_newline),
        _ => {
            let mut keys = SeenKeys::new(20_000);
            let (count, _, needs_newline) = if current.is_some() {
                scan_pool(&path, |text| keys.add(item_key(text)))?
            } else {
                (0, 0, false)
            };
            (keys, count, needs_newline)
        }
    };
    let saved = now();
    let mut added = Vec::new();
    for item in items {
        let Some(text) = item["text"].as_str() else {
            continue;
        };
        let key = item_key(text);
        if key.is_empty() || keys.has(&key) {
            continue;
        }
        added.push(json!({"key":key,"text":text,"ts":timestamp(&item["ts"]),"savedAt":saved,
            "origin":item["origin"].as_str().unwrap_or(""),"originUrl":item["originUrl"].as_str().unwrap_or("")}));
        keys.add(key);
    }
    if !added.is_empty() {
        if current.is_some() {
            append(&path, &added, needs_newline)?
        } else {
            files::write_bytes(&path, &encode(&added)?)?
        }
    }
    let total = count + added.len();
    if let Some(m) = file_stamp(&path)? {
        cache.pool = Some(Hot {
            stamp: m,
            keys,
            count: total,
            needs_newline: added.is_empty() && needs_newline,
        });
    }
    Ok(json!({"date":date,"added":added.len(),"total":total}))
}

fn rewrite(root: &Path, date: &str, day: &Day) -> Result<()> {
    check_date(date)?;
    let path = root.join("archive").join(format!("{date}.jsonl"));
    let mut bytes = Vec::new();
    // 删除别的条目时，恢复过孤立代理项的存量行仍按原始字节写回。
    for item in &day.items {
        if let Some(line) = item["id"]
            .as_str()
            .and_then(|id| day.preserved_lines.get(id))
        {
            bytes.extend_from_slice(line);
        } else {
            serde_json::to_writer(&mut bytes, item).map_err(|_| "条目序列化失败")?;
        }
        if bytes.last() != Some(&b'\n') {
            bytes.push(b'\n');
        }
    }
    if bytes.is_empty() {
        bytes.push(b'\n');
    }
    for line in &day.bad_lines {
        bytes.extend_from_slice(line);
        if bytes.last() != Some(&b'\n') {
            bytes.push(b'\n');
        }
    }
    // 总是先替换权威快照。清理旧格式出错时空快照仍在，避免退回已删条目。
    files::write_bytes(&path, &bytes)?;
    files::remove(&path.with_extension("json"))?;
    if day.items.is_empty() && day.bad_lines.is_empty() {
        files::remove(&path)?;
    }
    Ok(())
}

impl Store {
    pub fn list_days(&self) -> Result {
        self.run(|cache| Ok(Value::Array(list(&self.root, cache)?)))
    }
    pub fn read_day(&self, date: &str) -> Result {
        self.run(|_| {
            let d = day(&self.root, date)?;
            let mut result = json!({"date":date,"skipped":d.invalid});
            result["items"] = Value::Array(d.items);
            Ok(result)
        })
    }
    /// 数据库卡片分页。只保留最近展开的一天，且给驻留文件大小设上限。
    /// 和归档写入共用锁与文件版本，删除、恢复和外部更改后重新建立排序。
    pub fn read_day_page(&self, date: &str, offset: usize, limit: usize) -> Result {
        self.run(|cache| {
            let Some(m) = active(&self.root, date)? else {
                cache.page = None;
                return Ok(json!({
                    "date":date, "offset":offset, "total":0,
                    "items":[], "hasMore":false, "skipped":0
                }));
            };
            let day = match cache.page.take() {
                Some((previous, data)) if previous == m => data,
                _ => scan(&m.path, date)?,
            };
            let total = day.items.len();
            let start = offset.min(total);
            let end = start.saturating_add(limit.clamp(1, 200)).min(total);
            let result = json!({
                "date":date, "offset":offset, "total":total, "items":&day.items[start..end],
                "hasMore":end<total, "skipped":day.invalid
            });
            if end < total && m.size <= 32 * 1024 * 1024 && total <= 50_000 {
                cache.page = Some((m, day));
            }
            Ok(result)
        })
    }
    pub fn save_articles(&self, articles: &[Value], requirement: &str) -> Result {
        self.run(|cache| save(&self.root, cache, articles, requirement))
            .map_err(|e| format!("归档写入失败，{e}"))
    }
    pub fn save_pool(&self, items: &[Value]) -> Result {
        self.run(|cache| save_pool(&self.root, cache, items))
            .map_err(|e| format!("采集池写入失败，{e}"))
    }
    pub fn remove_item(&self, date: &str, id: &str) -> Result {
        self.run(|cache| {
            let mut d = day(&self.root, date)?;
            if d.broken_json {
                return Err("旧 JSON 含无法识别的记录，请修复后再删除".into());
            }
            let i = d
                .items
                .iter()
                .position(|a| a["id"] == id)
                .ok_or("记录已变化，请刷新后重试")?;
            d.items.remove(i);
            rewrite(&self.root, date, &d)?;
            *cache = Cache::default();
            Ok(json!({"ok":true,"remaining":d.items.len()}))
        })
    }
    pub fn remove_day(&self, date: &str) -> Result {
        self.run(|cache| {
            rewrite(&self.root, date, &Day::default())?;
            *cache = Cache::default();
            Ok(json!({"ok":true}))
        })
    }
    pub fn clear_all(&self) -> Result {
        self.run(|cache| {
            let days = list(&self.root, cache)?;
            let total = days.iter().filter_map(|d| d["count"].as_u64()).sum::<u64>();
            for date in indexed(&self.root, "archive")?.keys() {
                rewrite(&self.root, date, &Day::default())?;
            }
            for dir in ["archive", "pool"] {
                let path = self.root.join(dir);
                if !files::exists(&path)? {
                    continue;
                }
                for p in fs::read_dir(path).map_err(files::error)? {
                    let p = p.map_err(files::error)?.path();
                    let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if super::backup::managed(&format!("{dir}/{name}")) {
                        files::remove(&p)?;
                    }
                }
            }
            files::remove(&self.root.join("filter-cache.json"))?;
            *cache = Cache::default();
            Ok(json!({"ok":true,"cleared":true,"days":days.len(),"total":total}))
        })
    }
}
