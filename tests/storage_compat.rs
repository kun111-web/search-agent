//! 对照 0.2.37 的 .dedup-fix-test.js、.scrape-flow-test.js、.audit-fixes-test.js、.bugfix-test.js。
//! 每例只访问本次创建的临时目录。
use chrono::{Local, TimeZone};
use search_agent::storage::{
    Store,
    dedup::{SeenKeys, fingerprint, has_time, item_key, strip_tail_section},
};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, thread};

fn isolated() -> (tempfile::TempDir, Store) {
    let parent = std::env::current_dir().unwrap().join("out/qa-storage");
    fs::create_dir_all(&parent).unwrap();
    let t = tempfile::tempdir_in(parent).unwrap();
    let s = Store::new(t.path().join("数据"), t.path().join("独立备份"));
    for d in ["archive", "pool"] {
        fs::create_dir_all(s.root().join(d)).unwrap();
    }
    (t, s)
}
fn today() -> String {
    Local::now().format("%Y-%m-%d").to_string()
}
fn path(s: &Store, ext: &str) -> PathBuf {
    s.root().join(format!("archive/{}.{ext}", today()))
}
fn reload(s: &Store) -> Store {
    Store::new(s.root().to_owned(), s.backups().to_owned())
}

#[test]
fn javascript_fingerprints_match_legacy_utf16_and_counts() {
    // ID 来自旧版 Node crypto.update(itemKey(raw) || title + "\0" + summary)。
    let vectors = [
        ("😀".repeat(50) + "尾巴", "5339769269b4cda2"),
        ("𐐀".repeat(49) + "A😂B", "670c888a554615f1"),
        (
            "刚刚 11:12 刚才 123小时前 今天23秒前 测试 阅读45 评论(12) 万 关注".into(),
            "65807a28647f23f6",
        ),
        (
            "2026年10月2日 09:12:02 这个数据涨了4.37%，关注域名。 点赞12万 分享（ 21 ）".into(),
            "6b9f0aefa58b37ff",
        ),
        ("".into(), "f0ab3d556af0cad9"),
        ("短文 相似文章 短文".into(), "f61c25a359229da9"),
        (
            "12 sec ago 04/25 12:00:01 这个页面上的信息应完整保留。".into(),
            "681ed96e231fd8d0",
        ),
        ("ABC ᠎ ǅ x ΟΣ  20 mINutes AGО".into(), "260928252bf7f99a"),
    ];
    for (raw, id) in vectors {
        assert_eq!(
            fingerprint(&json!({"raw":raw,"title":"标题","summary":"摘要"})),
            id
        );
    }
    let body = "据相关报道，相关新闻发布会公布了区域发展规划。";
    assert_eq!(
        item_key(&format!(
            "刚才  {body} 分享20 点赞1.1万 转发12 评论(27) 阅读4k"
        )),
        body
    );
    for suffix in [
        "相似文章",
        "猜你喜欢",
        "热门推荐",
        "延伸阅读",
        "为您推荐",
        "相关阅读",
        "推荐阅读",
    ] {
        assert_eq!(
            strip_tail_section(&format!("{body} {suffix}\n不可混入")),
            body
        );
    }
    assert!(has_time("20 MINUTES AGO") && !has_time("１２:４０"));
    assert_eq!(item_key("A\u{feff}B\u{85}C"), "ab\u{85}c");
}

#[test]
fn electron_truncated_title_retains_rows_escapes_and_original_bytes() {
    let (_t, s) = isolated();
    let prefix = "字".repeat(39);
    let raw = format!("{prefix}😀完整原文");
    let truncated = format!(
        r#"{{"title":"{prefix}\ud83d","raw":"{raw}","summary":"\ud83d\ude00","source":"\\ud83d","match":"\udc00"}} "#
    );
    let literal = format!(r#"{{"title":"{prefix}�","raw":"{raw}","summary":"\ud83d\ude03"}}"#);
    let rows = [
        r#"{"id":"a","title":"上一条"}"#,
        &truncated,
        &literal,
        r#"{"id":"b","title":"下一条"}"#,
    ];
    let archive = s.root().join("archive");
    let mut original = Vec::new();
    for (date, ext, bytes) in [
        (
            "2025-02-01",
            "json",
            format!("{{\"items\":[{}]}}", rows.join(",")),
        ),
        ("2025-02-02", "jsonl", rows.join("\n")),
    ] {
        let name = format!("{date}.{ext}");
        fs::write(archive.join(&name), &bytes).unwrap();
        original.push((name, bytes));
        let d = s.read_day(date).unwrap();
        let records = d["items"].as_array().unwrap();
        assert_eq!(records.len(), 4);
        assert_eq!(d["skipped"], 0);
        assert_eq!(records[0]["title"], "上一条");
        assert_eq!(records[1]["title"], format!("{prefix}😀"));
        assert_eq!(records[1]["raw"], raw);
        assert_eq!(records[1]["source"], r"\ud83d");
        assert_eq!(records[1]["summary"], "😀");
        assert_eq!(records[1]["match"], "�");
        assert_eq!(records[2]["title"], format!("{prefix}�"));
        assert_eq!(records[2]["summary"], "😃");
        assert_eq!(records[3]["title"], "下一条");
    }
    let m = s.migrate().unwrap();
    assert_eq!(m["archiveCount"], 8);
    assert_eq!(m["skipped"], 0);
    assert_eq!(m["repairedUtf16"], 4);
    assert_eq!(m["status"], "partial");
    assert!(
        s.report().unwrap()["warnings"]
            .to_string()
            .contains("UTF-16")
    );
    let backup = s
        .backups()
        .join(m["backupId"].as_str().unwrap())
        .join("data/archive");
    for (name, bytes) in &original {
        assert_eq!(&fs::read_to_string(archive.join(name)).unwrap(), bytes);
        assert_eq!(&fs::read_to_string(backup.join(name)).unwrap(), bytes);
    }
    assert!(
        s.list_days()
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["count"] == 4)
    );
    s.remove_item("2025-02-02", "a").unwrap();
    assert!(
        fs::read_to_string(archive.join("2025-02-02.jsonl"))
            .unwrap()
            .contains(&truncated)
    );
    assert_eq!(
        reload(&s).read_day("2025-02-02").unwrap()["items"][0]["title"],
        format!("{prefix}😀")
    );
}

#[test]
fn prefix_min_in_utf16_and_fifo_bucket_eviction() {
    let mut seen = SeenKeys::new(2);
    let k = "😀".repeat(8);
    let short = "😀".repeat(7);
    seen.add(&short);
    assert!(!seen.has(&k));
    seen.add(&k);
    assert!(seen.has(&(k.clone() + "来源")));
    assert_eq!(seen.len(), 2);
    seen.add("另一条");
    assert!(!seen.has(&short));
    assert!(seen.has(&k));
    let mut reverse = SeenKeys::new(1);
    reverse.add(k.clone() + "来源");
    assert!(reverse.has(&k));
}

#[test]
fn authority_empty_snapshots_corrupt_tail_and_local_clock() {
    let (_t, s) = isolated();
    let a = s.root().join("archive");
    let saved = Local
        .with_ymd_and_hms(2026, 1, 1, 0, 7, 0)
        .single()
        .unwrap();
    let ts = saved.timestamp_millis();
    let legacy=json!({"items":[
        {"id":"old","time":"12月31日 23:58:00","savedAt":saved.to_rfc3339(),"raw":"甲","summary":"保留","extra":7},
        {"title":"只有入库时间","savedAt":saved.to_rfc3339()},
        {"title":"有时间戳","ts":ts+1}
    ]}).to_string();
    for day in 1..=5 {
        let ext = if day == 5 { "json.migrated" } else { "json" };
        fs::write(a.join(format!("2026-01-{day:02}.{ext}")), &legacy).unwrap();
    }
    fs::write(a.join("2026-01-02.jsonl"), "\n").unwrap();
    fs::write(a.join("2026-01-03.jsonl"), "").unwrap();
    let damaged = a.join("2026-01-04.jsonl");
    fs::write(
        &damaged,
        b"{\"id\":\"item\",\"title\":\"current\"}\n{\"broken\":\xff",
    )
    .unwrap();
    let d = s.read_day("2026-01-01").unwrap();
    let items = &d["items"];
    assert_eq!(items[0]["ts"], ts + 1);
    assert_eq!(items[1]["title"], "只有入库时间");
    assert_eq!(items[2]["ts"], ts - 9 * 60_000);
    assert_eq!(items[2]["extra"], 7);
    for date in ["2026-01-02", "2026-01-03", "2026-01-05"] {
        assert_eq!(s.read_day(date).unwrap()["items"], json!([]));
    }
    let m = s.migrate().unwrap();
    assert_eq!(m["archiveCount"], 4);
    assert_eq!(m["days"], 2);
    assert_eq!(m["skipped"], 1);
    assert_eq!(m["shadowedJson"], 3);
    assert_eq!(m["migratedFiles"], 1);
    assert_eq!(m["status"], "partial");
    let warnings = m["warnings"].to_string();
    assert!(warnings.contains("2026-01-03.jsonl") && warnings.contains("零字节"));
    assert!(!warnings.contains("2026-01-02.jsonl"));
    assert_eq!(
        fs::read_to_string(a.join("2026-01-03.json")).unwrap(),
        legacy
    );
    assert_eq!(s.list_days().unwrap()[0]["date"], "2026-01-04");
    s.remove_item("2026-01-04", "item").unwrap();
    assert!(fs::read(damaged).unwrap().ends_with(b"{\"broken\":\xff\n"));
    assert_eq!(reload(&s).list_days().unwrap().as_array().unwrap().len(), 1);
    assert!(s.read_day("../x").is_err() && s.remove_day("2026-01-01/../../x").is_err());
}

#[test]
fn synthetic_ids_distinguish_duplicate_records_and_no_id_legacy_entries() {
    let (_t, s) = isolated();
    let legacy = json!({"items":[
        {"raw":"同一条","title":"甲"},
        {"raw":"同一条","title":"乙"},
        {"id":"old","title":"丙"},
        {"id":"old","title":"丁"}
    ]});
    let date = "2020-12-12";
    fs::write(
        s.root().join(format!("archive/{date}.json")),
        legacy.to_string(),
    )
    .unwrap();
    let items = s.read_day(date).unwrap();
    assert_eq!(reload(&s).read_day(date).unwrap(), items);
    let ids = items["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        ids.iter().collect::<std::collections::HashSet<_>>().len(),
        4
    );
    for (count, id) in ids.iter().enumerate() {
        assert_eq!(
            reload(&s).remove_item(date, id).unwrap()["remaining"],
            3 - count
        );
    }
    assert_eq!(reload(&s).list_days().unwrap(), json!([]));
}

#[cfg(windows)]
#[test]
fn append_failure_after_hot_load_and_unwritable_snapshot_keep_original() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_t, s) = isolated();
    let target = path(&s, "jsonl");
    let first = json!({"title":"甲","raw":"第一条消息"});
    let next = json!({"title":"乙","raw":"第二条消息"});
    s.save_articles(&[first], "").unwrap();
    let original = fs::read(&target).unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&target)
        .unwrap();
    assert!(s.save_articles(std::slice::from_ref(&next), "").is_err());
    assert!(s.remove_day(&today()).is_err());
    drop(held);
    assert_eq!(fs::read(&target).unwrap(), original);
    assert_eq!(s.save_articles(&[next], "").unwrap()["added"], 1);
    assert_eq!(
        s.read_day(&today()).unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn old_json_upgrades_only_on_add_and_dedup_uses_original_text() {
    let (_t, s) = isolated();
    let day = today();
    let raw = "重要消息，某地区今日发布第二批项目清单。";
    let old =
        json!({"items":[{"id":"obsolete","title":"旧标题","raw":raw,"custom":"保留"}]}).to_string();
    fs::write(path(&s, "json"), &old).unwrap();
    let same = json!({"raw":format!("12:02 {raw} 推荐阅读 其他"),"title":"模型改写"});
    assert_eq!(
        s.save_articles(std::slice::from_ref(&same), "新要求")
            .unwrap()["added"],
        0
    );
    assert!(!path(&s, "jsonl").exists());
    let new = json!({"title":"乙","summary":"摘要","raw":"另一条重要快讯","origin":"站点","originUrl":"https://example.invalid/","ts":99});
    assert_eq!(
        s.save_articles(&[new.clone(), new], "筛选要求").unwrap()["added"],
        1
    );
    assert_eq!(fs::read_to_string(path(&s, "json.migrated")).unwrap(), old);
    let s = reload(&s);
    assert_eq!(s.save_articles(&[same], "").unwrap()["total"], 2);
    let d = s.read_day(&day).unwrap();
    assert_eq!(d["items"][1]["custom"], "保留");
    assert_eq!(d["items"][0]["requirement"], "筛选要求");
    assert_eq!(d["items"][0]["pageUrl"], "https://example.invalid/");
    s.remove_item(&day, "obsolete").unwrap();
    s.remove_day(&day).unwrap();
    assert_eq!(reload(&s).list_days().unwrap(), json!([]));
    assert_eq!(reload(&s).migrate().unwrap()["archiveCount"], 0);
}

#[test]
fn append_does_not_join_bad_tail_and_failure_allows_retry() {
    let (_t, s) = isolated();
    let target = path(&s, "jsonl");
    fs::create_dir(&target).unwrap();
    let row = json!({"title":"新消息","summary":"正文"});
    assert!(
        s.save_articles(std::slice::from_ref(&row), "")
            .unwrap_err()
            .contains("归档写入失败")
    );
    fs::remove_dir(&target).unwrap();
    fs::write(&target, "{\"title\":\"甲\"}\n{\"incomplete").unwrap();
    // 首次尝试只有旧记录，下一批真正写入仍必须补齐分隔符。
    assert_eq!(
        s.save_articles(&[json!({"title":"甲"})], "").unwrap()["added"],
        0
    );
    assert_eq!(
        s.save_articles(&[row.clone(), row.clone()], "").unwrap()["added"],
        1
    );
    let s = reload(&s);
    assert_eq!(s.save_articles(&[row], "").unwrap()["added"], 0);
    assert_eq!(s.read_day(&today()).unwrap()["skipped"], 1);
    assert_eq!(
        s.read_day(&today()).unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(
        fs::read_to_string(target)
            .unwrap()
            .contains("{\"incomplete\n{")
    );
}

#[test]
fn old_pool_key_is_never_trusted_and_original_survives_partial_records() {
    let (_t, s) = isolated();
    let path = s.root().join(format!("pool/{}.jsonl", today()));
    let original = "重要会议的第一批项目已完成全部审批流程";
    let raw = format!("{{\"key\":\"\\ud83d\",\"text\":\"{original}\"}}\n坏尾行");
    fs::write(&path, &raw).unwrap();
    let result = s
        .save_pool(&[
            json!({"text":format!("15:12 {original} 栏目名")}),
            json!({"text":"第二条完整消息","origin":"来源","ts":77}),
        ])
        .unwrap();
    assert_eq!(result["added"], 1);
    let report = s.migrate().unwrap();
    assert_eq!(report["poolCount"], 2);
    assert_eq!(report["skipped"], 1);
    assert!(fs::read_to_string(path).unwrap().starts_with(&raw));
    assert_eq!(
        reload(&s)
            .save_pool(&[json!({"text":"第二条完整消息 分享2"})])
            .unwrap()["added"],
        0
    );
}

#[test]
fn concurrent_batches_and_complete_exports() {
    let (temp, s) = isolated();
    let handles:Vec<_>=(0..5).map(|n|{
        let store=s.clone();
        thread::spawn(move||{
            let batch:Vec<_>=(0..10).map(|i|json!({"title":format!("=FORMULA {n}:{i}"),"raw":format!("第{n}组第{i}条,\"换行\"\n第二行"),"origin":"采集站点","ts":12345})).collect();
            store.save_articles(&batch,"测试").unwrap();
        })
    }).collect();
    for handle in handles {
        handle.join().unwrap();
    }
    fs::write(
        s.root().join("archive/2000-01-01.json"),
        r#"{"items":[{"title":"早先内容","custom":"旧字段"}]}"#,
    )
    .unwrap();
    assert_eq!(s.status().unwrap()["archiveCount"], 51);
    for ext in ["csv", "json", "md"] {
        let file = temp.path().join(format!("导出.{ext}"));
        let all = s.export(None, &file).unwrap();
        assert_eq!(all["dayCount"], 2);
        assert_eq!(all["itemCount"], 51);
        let doc = fs::read_to_string(&file).unwrap();
        assert!(doc.contains("早先内容") && doc.contains("采集站点") && doc.contains("第二行"));
        if ext == "csv" {
            assert!(
                doc.starts_with('\u{feff}')
                    && doc.contains("'=FORMULA")
                    && doc.contains("\"\"换行\"\"")
            );
        }
        if ext == "json" {
            let parsed: Value = serde_json::from_str(&doc).unwrap();
            assert_eq!(parsed["days"][1]["items"][0]["custom"], "旧字段");
        }
        let today = s.export(Some(&today()), &file).unwrap();
        assert_eq!(today["itemCount"], 50);
        assert!(!fs::read_to_string(file).unwrap().contains("早先内容"));
    }
    assert!(
        s.export(None, &s.root().join("agent-settings.json"))
            .is_err()
    );
    s.save_cache(&json!({"entries":[["id",null]]})).unwrap();
    s.save_pool(&[json!({"text":"底稿"})]).unwrap();
    assert_eq!(s.clear_all().unwrap()["total"], 51);
    assert_eq!(reload(&s).list_days().unwrap(), json!([]));
    assert_eq!(s.read_cache().unwrap()["entries"], json!([]));
    assert_eq!(fs::read_dir(s.root().join("pool")).unwrap().count(), 0);
}

#[test]
fn paged_day_tracks_appends_external_edits_and_all_destructive_actions() {
    let (_temp, s) = isolated();
    let date = today();
    let rows = (1..=120)
        .map(|i| json!({"title":format!("记录{i}"),"ts":i}))
        .collect::<Vec<_>>();
    s.save_articles(&rows, "").unwrap();
    let snapshot = s.backup().unwrap();
    let first = s.read_day_page(&date, 0, 50).unwrap();
    assert_eq!(first["total"], 120);
    assert_eq!(first["items"].as_array().unwrap().len(), 50);
    assert_eq!(first["hasMore"], true);
    assert_eq!(
        s.read_day_page(&date, 50, 50).unwrap()["items"][0]["ts"],
        70
    );
    assert_eq!(
        s.read_day_page(&date, 100, 50).unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        20
    );
    assert_eq!(
        s.read_day_page(&date, usize::MAX, 50).unwrap()["items"],
        json!([])
    );
    s.read_day_page(&date, 0, 50).unwrap();
    s.save_articles(&[json!({"title":"后来新增","ts":999})], "")
        .unwrap();
    let new = s.read_day_page(&date, 0, 50).unwrap();
    assert_eq!(new["total"], 121);
    assert_eq!(new["items"][0]["ts"], 999);
    s.remove_item(&date, new["items"][0]["id"].as_str().unwrap())
        .unwrap();
    assert_eq!(s.read_day_page(&date, 0, 50).unwrap(), first);
    let file = path(&s, "jsonl");
    fs::write(
        file,
        "{\"title\":\"外部修改\",\"ts\":88}\n{\"title\":\"旧内容\"}",
    )
    .unwrap();
    assert_eq!(
        s.read_day_page(&date, 0, 1).unwrap()["items"][0]["title"],
        "外部修改"
    );
    s.restore(snapshot["id"].as_str().unwrap()).unwrap();
    assert_eq!(s.read_day_page(&date, 0, 50).unwrap(), first);
    s.remove_day(&date).unwrap();
    assert_eq!(s.read_day_page(&date, 0, 50).unwrap()["total"], 0);
    s.restore(snapshot["id"].as_str().unwrap()).unwrap();
    assert_eq!(s.read_day_page(&date, 0, 50).unwrap(), first);
    s.clear_all().unwrap();
    assert_eq!(s.read_day_page(&date, 0, 50).unwrap()["items"], json!([]));
}
