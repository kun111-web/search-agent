//! 隔离的本地磁盘测试，包含 Windows DPAPI、拒绝共享、恢复日志与清单校验。
use search_agent::storage::Store;
use serde_json::{Value, json};
use std::{fs, path::Path};

fn isolated() -> (tempfile::TempDir, Store) {
    let parent = std::env::current_dir().unwrap().join("out/qa-storage");
    fs::create_dir_all(&parent).unwrap();
    let temp = tempfile::tempdir_in(parent).unwrap();
    let store = Store::new(temp.path().join("data"), temp.path().join("backups"));
    fs::create_dir_all(store.root()).unwrap();
    (temp, store)
}
fn put(store: &Store, name: &str, data: &str) {
    let p = store.root().join(name);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}
fn reload(store: &Store) -> Store {
    Store::new(store.root().to_owned(), store.backups().to_owned())
}
fn json_file(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn id(backup: &Value) -> &str {
    backup["id"].as_str().unwrap()
}
const DAY: &str = "2025-01-01";
const FILE: &str = "archive/2025-01-01.jsonl";
const SETTINGS: &str = "agent-settings.json";

#[test]
fn fresh_and_legacy_idempotence_ignores_browser_profile() {
    let (_temp, s) = isolated();
    for name in [
        "Partitions/search-agent/Cookies",
        "Network/fake",
        "Local State",
        "Local Storage/sample",
        "WebView2/Default/nothing",
    ] {
        put(&s, name, "private simulated browser data");
    }
    assert_eq!(s.preflight().unwrap()["files"], 0);
    assert_eq!(s.migrate().unwrap()["status"], "fresh");
    assert_eq!(s.report().unwrap()["status"], "fresh");
    assert_eq!(s.status().unwrap()["backups"], json!([]));
    put(
        &s,
        FILE,
        r#"{"title":"甲","summary":"摘要","origin":"来源","requirement":"筛选","raw":"原文"}"#,
    );
    assert_eq!(reload(&s).migrate().unwrap()["status"], "fresh");
    assert_eq!(s.status().unwrap()["archiveCount"], 1);
    let backup = s.backup().unwrap();
    assert_eq!(backup["files"], 1);
    assert_eq!(s.verify(id(&backup)).unwrap(), backup);
    assert_eq!(s.backup().unwrap(), backup);
    let data = s.backups().join(id(&backup)).join("data");
    assert_eq!(fs::read_dir(data).unwrap().count(), 1);
    assert_eq!(s.status().unwrap()["backups"].as_array().unwrap().len(), 1);
    let distinct = Store::new(s.root().to_owned(), s.root().join("nested"));
    assert!(distinct.backup().is_err());
}

#[test]
fn backup_restore_verifies_all_files_and_preserves_newer_snapshot() {
    let (_temp, s) = isolated();
    put(&s, FILE, r#"{"id":"a","title":"甲","raw":"旧原文"}"#);
    put(&s, "pool/2025-01-01.jsonl", r#"{"text":"原始采集"}"#);
    put(&s, "archive/2024-12-31.json.migrated", "ignored");
    put(&s, SETTINGS, r#"{"model":"旧模型","batchSize":16}"#);
    let first = s.backup().unwrap();
    let m = s.migrate().unwrap();
    assert_eq!(m["status"], "completed");
    assert_eq!(s.report().unwrap(), m);
    assert_eq!(m["files"], 4);
    assert_eq!(m["bytes"], first["bytes"]);
    assert_eq!(m["backupId"], first["id"]);
    assert_eq!(m["archiveCount"], 1);
    assert_eq!(m["poolCount"], 1);
    assert_eq!(m["migratedFiles"], 1);
    assert_eq!(
        fs::read_to_string(s.root().join(FILE)).unwrap(),
        r#"{"id":"a","title":"甲","raw":"旧原文"}"#
    );
    assert_eq!(reload(&s).migrate().unwrap(), m);
    s.remove_day(DAY).unwrap();
    s.save_settings(&json!({"model":"后续修改"})).unwrap();
    put(
        &s,
        "archive/2025-01-02.json",
        r#"{"items":[{"title":"乙"}]}"#,
    );
    assert_eq!(reload(&s).migrate().unwrap(), m);
    assert_eq!(s.read_day(DAY).unwrap()["items"], json!([]));
    let result = s.restore(id(&first)).unwrap();
    let before = result["before"].as_str().unwrap();
    assert_ne!(before, id(&first));
    assert_eq!(s.status().unwrap()["backups"].as_array().unwrap().len(), 2);
    assert_eq!(s.read_day(DAY).unwrap()["items"][0]["raw"], "旧原文");
    assert_eq!(s.settings().unwrap()["model"], "旧模型");
    assert_eq!(s.read_day("2025-01-02").unwrap()["items"], json!([]));
    s.restore(before).unwrap();
    assert_eq!(s.settings().unwrap()["model"], "后续修改");
    assert_eq!(s.read_day("2025-01-02").unwrap()["items"][0]["title"], "乙");
    assert_eq!(s.read_day(DAY).unwrap()["items"], json!([]));
    assert_eq!(s.backup().unwrap()["id"], before);
}

#[test]
fn report_cannot_be_redirected_to_user_file() {
    let (_tmp, s) = isolated();
    let mut m = s.migrate().unwrap();
    put(&s, SETTINGS, r#"{"model":"must never appear in report"}"#);
    m["reportPath"] = json!(s.root().join(SETTINGS));
    put(&s, "migration/state.json", &m.to_string());
    assert!(s.report().unwrap().get("model").is_none());
    m["backupId"] = json!("../../agent-settings");
    put(&s, "migration/state.json", &m.to_string());
    assert!(s.report().is_err());
}

#[test]
fn acknowledgement_must_match_current_report_time() {
    let (_temp, s) = isolated();
    put(&s, FILE, r#"{"title":"旧记录"}"#);
    let state = s.migrate().unwrap();
    let path = s.root().join("migration/ack.txt");
    assert!(s.acknowledge("wrong-date").is_err());
    assert!(!path.exists());
    s.acknowledge(state["checkedAt"].as_str().unwrap()).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        state["checkedAt"].to_string()
    );
    s.acknowledge(&state["checkedAt"].to_string()).unwrap();
    assert!(s.acknowledge("stale").is_err());
    assert_eq!(json_file(&path), state["checkedAt"]);
}

#[test]
fn export_may_not_overwrite_config_archives_or_backups() {
    let (temp, s) = isolated();
    put(&s, FILE, r#"{"title":"不可损坏"}"#);
    put(&s, SETTINGS, r#"{"model":"原有设置"}"#);
    let b = s.backup().unwrap();
    let dir = s.backups().join(id(&b));
    for path in [
        s.root().join(SETTINGS),
        s.root().join("archive/2025-01-01.json"),
        dir.join("manifest.json"),
        dir.join("data/agent-settings.json"),
        temp.path().join("data/../data/agent-settings.json"),
        temp.path().join("file:stream.json"),
    ] {
        assert!(s.export(None, &path).is_err());
    }
    #[cfg(windows)]
    assert!(
        s.export(None, &temp.path().join("DaTa/AGENT-settings.JSON"))
            .is_err()
    );
    assert_eq!(json_file(&s.root().join(SETTINGS))["model"], "原有设置");
    assert_eq!(s.verify(id(&b)).unwrap(), b);
    let allowed = temp.path().join("independent.json");
    s.export(Some(DAY), &allowed).unwrap();
    assert_eq!(json_file(&allowed)["itemCount"], 1);
}

#[test]
fn failed_backup_keeps_old_database_and_partial_copy_is_not_a_snapshot() {
    let (_tmp, s) = isolated();
    put(&s, FILE, r#"{"title":"原归档"}"#);
    fs::write(s.backups(), "not a backup directory").unwrap();
    assert!(s.migrate().is_err());
    assert_eq!(json_file(&s.root().join(FILE))["title"], "原归档");
    assert!(!s.root().join("migration/state.json").exists());
    fs::remove_file(s.backups()).unwrap();
    let partial = s.backups().join(".creating-abandoned");
    fs::create_dir_all(&partial).unwrap();
    fs::write(partial.join("manifest.json"), "partial").unwrap();
    let report = s.migrate().unwrap();
    assert_eq!(report["status"], "completed");
    assert_eq!(s.status().unwrap()["backups"].as_array().unwrap().len(), 1);
    assert_eq!(
        s.verify(report["backupId"].as_str().unwrap()).unwrap()["archiveCount"],
        1
    );
}

#[test]
fn tamper_and_invalid_ids_never_modify_current_data() {
    let (_temp, s) = isolated();
    put(&s, FILE, r#"{"title":"甲"}"#);
    let a = s.backup().unwrap();
    put(&s, FILE, r#"{"title":"乙"}"#);
    let b = s.backup().unwrap();
    let first = s.backups().join(id(&a));
    fs::write(first.join("data").join(FILE), r#"{"title":"丙"}"#).unwrap();
    assert!(s.verify(id(&a)).is_err());
    assert!(s.restore(id(&a)).is_err());
    assert_eq!(s.read_day(DAY).unwrap()["items"][0]["title"], "乙");
    fs::write(s.backups().join(id(&b)).join("manifest.json"), "{}").unwrap();
    assert!(s.restore(id(&b)).is_err());
    for invalid in ["", "../data", "..\\", "C:\\", "ZZZ"] {
        assert!(s.restore(invalid).is_err());
    }
    assert_eq!(s.read_day(DAY).unwrap()["items"][0]["title"], "乙");
}

#[test]
fn interrupted_restore_rolls_back_and_stale_journal_rejects_new_writes() {
    let (_temp, s) = isolated();
    let recovery = "migration/recovery.json";
    put(&s, FILE, r#"{"title":"甲"}"#);
    put(&s, SETTINGS, r#"{"model":"old"}"#);
    let a = s.backup().unwrap();
    put(&s, FILE, r#"{"title":"乙"}"#);
    put(&s, SETTINGS, r#"{"model":"new"}"#);
    let b = s.backup().unwrap();
    let journal = json!({"before":b["id"],"target":a["id"]}).to_string();
    put(&s, recovery, &journal);
    put(&s, FILE, r#"{"title":"甲"}"#); // 模拟第一个文件已替换时停电
    assert!(s.save_settings(&json!({"model":"dirty"})).is_err());
    reload(&s).migrate().unwrap();
    assert_eq!(s.settings().unwrap()["model"], "new");
    assert_eq!(s.read_day(DAY).unwrap()["items"][0]["title"], "乙");
    assert!(!s.root().join(recovery).exists());
    put(&s, recovery, &journal);
    put(&s, FILE, r#"{"title":"新写入"}"#);
    assert!(reload(&s).migrate().is_err());
    assert_eq!(json_file(&s.root().join(FILE))["title"], "新写入");
    assert!(s.root().join(recovery).exists());
}

#[test]
fn interrupted_migration_reuses_verified_snapshot_and_corrupt_files_are_preserved() {
    let (_temp, s) = isolated();
    let corrupt = r#"{"model":"incomplete"#;
    put(&s, SETTINGS, corrupt);
    put(&s, "archive/2025-01-01.json", "{");
    put(
        &s,
        "archive/2025-01-02.jsonl",
        r#"{"title":"其他日期可用"}"#,
    );
    put(&s, "pool/2025-01-02.jsonl", "坏行");
    let verified = s.backup().unwrap();
    put(
        &s,
        "migration/state.json",
        r#"{"status":"preparing","schema":1}"#,
    );
    let report = reload(&s).migrate().unwrap();
    assert_eq!(report["backupId"], verified["id"]);
    assert_eq!(report["status"], "partial");
    assert_eq!(report["archiveCount"], 1);
    assert_eq!(report["skipped"], 2);
    assert_eq!(s.status().unwrap()["backups"].as_array().unwrap().len(), 1);
    assert_eq!(s.settings().unwrap()["model"], "");
    assert_eq!(
        fs::read_to_string(s.root().join(SETTINGS)).unwrap(),
        corrupt
    );
    put(&s, SETTINGS, "invalid again");
    s.save_settings(&json!({"model":"restored"})).unwrap();
    assert_eq!(
        fs::read_to_string(s.root().join("agent-settings.json.corrupt")).unwrap(),
        corrupt
    );
    assert!(fs::read_dir(s.root()).unwrap().flatten().any(|e| {
        e.file_name()
            .to_string_lossy()
            .starts_with("agent-settings.json.corrupt-")
    }));
}

#[test]
fn reinstalling_electron_refreshes_reports_and_never_reuses_stale_counts() {
    let (_temp, s) = isolated();
    let fresh = s.migrate().unwrap();
    assert_eq!(fresh["status"], "fresh");
    let empty = s.backup().unwrap();
    let installed = s.migrate_legacy(id(&empty)).unwrap();
    assert_eq!(installed["legacy"], true);
    assert_eq!(installed["archiveCount"], 0);
    put(&s, FILE, "{\"title\":\"新记录\"}\n{\"broken\"");
    assert!(s.migrate_legacy(id(&empty)).is_err());
    assert_eq!(s.report().unwrap(), installed);
    let partial = s.backup().unwrap();
    let next = s.migrate_legacy(id(&partial)).unwrap();
    assert_eq!(next["status"], "partial");
    assert_eq!(next["archiveCount"], 1);
    s.acknowledge(&next["checkedAt"].to_string()).unwrap();
    put(&s, FILE, "{\"title\":\"修复后\"}\n{\"title\":\"后来新增\"}");
    let clean = s.backup().unwrap();
    let m = s.migrate_legacy(id(&clean)).unwrap();
    assert_eq!(m["status"], "completed");
    assert_eq!(m["archiveCount"], 2);
    assert_eq!(s.migrate().unwrap(), m);
    let repeated = s.migrate_legacy(id(&clean)).unwrap();
    assert_ne!(repeated["reportPath"], m["reportPath"]);
    assert_ne!(repeated["checkedAt"], m["checkedAt"]);
    assert_eq!(s.report().unwrap(), repeated);
    assert_eq!(s.status().unwrap()["backups"].as_array().unwrap().len(), 3);
    assert_eq!(
        json_file(&s.root().join("migration/ack.txt")),
        next["checkedAt"]
    );
    for report in [&fresh, &installed, &next, &m, &repeated] {
        assert_eq!(
            &json_file(Path::new(report["reportPath"].as_str().unwrap())),
            report
        );
    }
    // 模拟安装器回滚时只复原旧状态。报告和确认时间仍按原状态解析。
    put(&s, "migration/state.json", &next.to_string());
    assert_eq!(s.report().unwrap(), next);
    assert_eq!(s.migrate().unwrap(), next);
    assert!(s.migrate_legacy("../invalid").is_err());
}

#[test]
fn restore_never_copies_or_removes_unmanaged_files_even_with_old_manifest() {
    use sha2::{Digest, Sha256};
    let (_temp, s) = isolated();
    put(&s, FILE, r#"{"title":"旧数据"}"#);
    let attachments = [
        "archive/note.md",
        "pool/attachments/day.jsonl",
        "pool/2025-01-01.json",
        "archive/2025-02-30.jsonl",
        "archive/.tmp-unknown",
        "agent-settings.json.corrupt-notes",
    ];
    for name in attachments {
        put(&s, name, "私有附加内容");
    }
    let first = s.backup().unwrap();
    assert_eq!(first["files"], 1);
    let dir = s.backups().join(id(&first));
    let mut manifest = json_file(&dir.join("manifest.json"));
    for name in attachments {
        assert!(!dir.join("data").join(name).exists());
        put(&s, name, "改动后的附加内容");
    }
    let names = [
        "archive/note.md",
        "archive/missing.txt",
        "pool/attachments/day.jsonl",
    ];
    let bytes = b"old attachment";
    for name in names {
        manifest["entries"][name] =
            json!({"bytes":bytes.len(),"sha256":format!("{:x}",Sha256::digest(bytes))});
    }
    let content = serde_json::to_vec_pretty(&manifest).unwrap();
    let prior_id = format!("{:x}", Sha256::digest(&content));
    let prior = s.backups().join(&prior_id);
    fs::create_dir_all(prior.join("data/archive")).unwrap();
    fs::create_dir_all(prior.join("data/pool/attachments")).unwrap();
    fs::write(prior.join("manifest.json"), content).unwrap();
    for name in names {
        fs::write(prior.join("data").join(name), bytes).unwrap();
    }
    fs::copy(dir.join("data").join(FILE), prior.join("data").join(FILE)).unwrap();
    put(&s, FILE, r#"{"title":"新数据"}"#);
    put(&s, "archive/new.txt", "新附件");
    s.restore(&prior_id).unwrap();
    assert_eq!(s.read_day(DAY).unwrap()["items"][0]["title"], "旧数据");
    for name in attachments {
        assert_eq!(
            fs::read_to_string(s.root().join(name)).unwrap(),
            "改动后的附加内容"
        );
    }
    assert!(!s.root().join("archive/missing.txt").exists());
    assert_eq!(
        fs::read_to_string(s.root().join("archive/new.txt")).unwrap(),
        "新附件"
    );
}

#[test]
fn incompatible_key_kept_blank_in_ui_preserved_on_disk_and_other_settings_migrate() {
    let (_temp, s) = isolated();
    let key = "enc:v1:djEw";
    let unknown = "enc:unknown:masked";
    let raw = json!({"baseUrl":"https://model.invalid","model":"old","apiFormat":"responses",
        "apiKey":key,"fallbackApiKey":unknown,"fallbackModel":"secondary","newField":7});
    put(&s, SETTINGS, &raw.to_string());
    let report = s.migrate().unwrap();
    assert!(!report.to_string().contains(key));
    assert_eq!(report["status"], "partial");
    assert_eq!(s.settings().unwrap()["apiKey"], "");
    let public = s
        .save_settings(&json!({"apiKey":"","fallbackApiKey":"","batchSize":16}))
        .unwrap();
    assert_eq!(public["hasKey"], false);
    assert_eq!(public["model"], "old");
    assert_eq!(public["apiFormat"], "responses");
    assert!(public["keyWarning"].as_str().unwrap().contains("重新填写"));
    let disk = json_file(&s.root().join(SETTINGS));
    assert_eq!(disk["apiKey"], key);
    assert_eq!(disk["fallbackApiKey"], unknown);
    assert_eq!(disk["newField"], 7);
    assert_eq!(disk["batchSize"], 16);
    assert!(
        s.save_settings(&json!({"baseUrl":"https://other.invalid"}))
            .is_err()
    );
    assert_eq!(json_file(&s.root().join(SETTINGS)), disk);
    s.save_settings(&json!({"clearApiKey":true})).unwrap();
    assert_eq!(json_file(&s.root().join(SETTINGS))["apiKey"], "");
}

#[cfg(windows)]
#[test]
fn windows_dpapi_save_reload_never_returns_key_to_ui_or_diagnostics() {
    let (_temp, s) = isolated();
    let synthetic = "generated synthetic test value";
    let result=s.save_settings(&json!({
       "apiKey":synthetic,"model":"primary","baseUrl":"https://a.invalid",
       "fallbackApiKey":synthetic,"fallbackModel":"secondary","fallbackBaseUrl":"https://b.invalid",
       "apiFormat":"responses","fallbackApiFormat":"chat"
    })).unwrap();
    assert!(result["hasKey"] == true && result["hasFallbackKey"] == true);
    let stored = fs::read_to_string(s.root().join(SETTINGS)).unwrap();
    assert!(!stored.contains(synthetic) && stored.contains("enc:dpapi:"));
    assert!(!result.to_string().contains(synthetic));
    assert!(reload(&s).settings().unwrap()["apiKey"] == synthetic);
    assert!(s.settings().unwrap()["fallbackApiKey"] == synthetic);
    assert!(
        s.save_settings(&json!({"fallbackBaseUrl":"https://another.invalid","fallbackApiKey":""}))
            .is_err()
    );
    assert!(s.save_settings(&json!({"batchSize":8,"apiKey":""})).is_ok());
    assert!(s.settings().unwrap()["apiKey"] == synthetic);
    assert!(!s.backup().unwrap().to_string().contains(synthetic));
    assert!(!s.migrate().unwrap().to_string().contains(synthetic));
    assert!(!s.status().unwrap().to_string().contains(synthetic));
}

#[test]
fn session_default_sites_panel_parameters_and_isolated_roots() {
    let (_a, s) = isolated();
    let (_b, other) = isolated();
    assert_eq!(s.settings().unwrap()["defaultSites"], json!([]));
    let sites =
        json!([{"url":"https://A.invalid","label":"A"},{"url":"https://a.invalid/","label":"B"}]);
    let p = s
        .save_settings(
            &json!({"defaultSites":sites,"batchSize":44,"refreshSeconds":7000,"maxMinutes":-2}),
        )
        .unwrap();
    assert_eq!(
        p["defaultSites"],
        json!([{"url":"https://a.invalid/","label":"A"}])
    );
    assert_eq!(p["batchSize"], 32);
    assert_eq!(p["refreshSeconds"], 3600);
    assert_eq!(p["maxMinutes"], 0);
    assert_eq!(other.settings().unwrap()["defaultSites"], json!([]));
    for v in [
        "file:///x",
        "javascript:alert(1)",
        "http://user:pass@x.invalid",
        "http://user@x.invalid",
        "http:example.invalid",
        "https://",
        "https:///test",
    ] {
        assert!(
            s.save_settings(&json!({"defaultSites":[{"url":v}]}))
                .is_err()
        );
    }
    let sites = json!([{"url":"https://a.invalid"},{"url":"https://b.invalid"},{"url":"https://c.invalid"}]);
    assert!(s.save_settings(&json!({"defaultSites":sites})).is_err());
    let input = json!({"tabs":[{"url":"https://a.invalid","title":"A"},{"url":"about:blank"},{"url":"http://b.invalid"}],"collectorOpen":true,"activeIndex":2});
    s.save_session(&input).unwrap();
    let session = reload(&s).read_session().unwrap();
    assert_eq!(session["tabs"].as_array().unwrap().len(), 2);
    assert_eq!(session["collectorOpen"], true);
    assert_eq!(session["activeIndex"], 1);
    s.save_panel(&json!({"width":-1,"height":1300,"fontScale":1.154}))
        .unwrap();
    let panel = s.read_panel().unwrap();
    assert_eq!(panel, json!({"width":220,"height":1300,"fontScale":1.15}));
}

#[cfg(windows)]
#[test]
fn locked_files_prevent_unsafe_backup_and_do_not_revive_deleted_records() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_temp, s) = isolated();
    let legacy = "archive/2025-01-01.json";
    put(&s, legacy, r#"{"items":[{"id":"locked","title":"甲"}]}"#);
    let open = |sharing| {
        fs::OpenOptions::new()
            .read(true)
            .share_mode(sharing)
            .open(s.root().join(legacy))
            .unwrap()
    };
    let held = open(0);
    assert!(s.preflight().is_err());
    assert!(s.migrate().is_err());
    assert!(!s.root().join("migration/state.json").exists());
    drop(held);
    s.migrate().unwrap();
    let no_delete = open(1);
    assert!(s.remove_item(DAY, "locked").is_err());
    drop(no_delete);
    assert!(s.root().join(legacy).exists());
    assert_eq!(reload(&s).read_day(DAY).unwrap()["items"], json!([]));
    assert_eq!(s.list_days().unwrap(), json!([]));
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(s.root().join("migration/storage.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(reload(&s).backup().is_err());
    drop(lock);
    assert!(s.backup().is_ok());
}
