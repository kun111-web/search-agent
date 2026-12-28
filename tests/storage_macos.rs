//! Real macOS filesystem tests. Credential tests require the QA-only temporary
//! keychain provider, including when this file is run outside CI.
#![cfg(target_os = "macos")]

use search_agent::storage::Store;
use serde_json::json;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

const SETTINGS: &str = "agent-settings.json";
fn case() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().join("资料"), dir.path().join("快照"));
    (dir, store)
}

#[test]
fn protected_directories_files_lock_and_links() {
    let (dir, s) = case();
    s.save_settings(&json!({"batchSize":3})).unwrap();
    let settings = s.root().join(SETTINGS);
    let backup = s.backup().unwrap();
    let snap = s.backups().join(backup["id"].as_str().unwrap());
    let lock = s.root().join("migration/storage.lock");
    for p in [
        s.root(),
        s.backups(),
        &settings,
        &lock,
        &snap,
        &snap.join("data"),
        &snap.join("data").join(SETTINGS),
    ] {
        assert_eq!(fs::metadata(p).unwrap().permissions().mode() & 0o077, 0);
    }
    let writer = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock)
        .unwrap();
    writer.try_lock().unwrap();
    assert!(s.backup().is_err());
    drop(writer);
    let outside = dir.path().join("external.json");
    fs::write(&outside, "{}").unwrap();
    fs::remove_file(&settings).unwrap();
    symlink(&outside, &settings).unwrap();
    assert!(s.settings().is_err());
    assert!(s.save_settings(&json!({"batchSize":6})).is_err());
    assert!(s.backup().is_err());
    assert!(Store::prepare_api_import(&settings).is_err());
    fs::remove_file(&settings).unwrap();
    fs::hard_link(&outside, &settings).unwrap();
    assert!(s.backup().is_err());
    fs::remove_file(&settings).unwrap();
    let alias = dir.path().join("alias");
    symlink(s.root(), &alias).unwrap();
    assert!(Store::new(alias, s.backups().to_owned()).migrate().is_err());
    symlink(dir.path(), s.root().join("archive")).unwrap();
    assert!(s.save_articles(&[json!({"title":"test"})], "").is_err());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "{}");
}

#[test]
fn read_only_directory_rejects_replacement_and_retains_old_data() {
    let (_dir, s) = case();
    s.save_settings(&json!({"batchSize":3})).unwrap();
    let path = s.root().join(SETTINGS);
    let original = fs::read(&path).unwrap();
    let permissions = fs::metadata(s.root()).unwrap().permissions();
    fs::set_permissions(s.root(), fs::Permissions::from_mode(0o500)).unwrap();
    let failed = s.save_settings(&json!({"batchSize":10}));
    fs::set_permissions(s.root(), permissions).unwrap();
    assert!(failed.unwrap_err().contains("权限"));
    assert!(fs::read(path).unwrap() == original);
}

#[test]
fn mac_panel_accepts_only_complete_bounded_coordinate_pairs() {
    let (_dir, s) = case();
    s.save_panel(&json!({"x":-250.5,"y":-34.0})).unwrap();
    let panel = s.read_panel().unwrap();
    assert_eq!(panel["x"], -250.5);
    assert_eq!(panel["y"], -34.0);
    s.save_panel(&json!({"x":2_000_000, "y":40})).unwrap();
    assert_eq!(s.read_panel().unwrap(), panel);
}

#[test]
fn foreign_dpapi_is_preserved_through_import_and_restore() {
    let (dir, s) = case();
    let file = dir.path().join("provided.json");
    let input =
        json!({"apiKey":"enc:dpapi:Zm9yZWlnbg==", "baseUrl":"https://a.invalid", "model":"m"});
    fs::write(&file, input.to_string()).unwrap();
    let (prompt, apply) = Store::prepare_api_import(&file).unwrap();
    assert!(prompt.contains("补填") && !prompt.contains("enc:dpapi"));
    let saved = apply(&s).unwrap();
    assert!(saved["keyWarning"].as_str().unwrap().contains("重新填写"));
    assert!(saved["hasKey"] == false && s.settings().unwrap()["apiKey"] == "");
    let b = s.backup().unwrap();
    s.save_settings(&json!({"clearApiKey":true})).unwrap();
    s.restore(b["id"].as_str().unwrap()).unwrap();
    let stored: serde_json::Value =
        serde_json::from_slice(&fs::read(s.root().join(SETTINGS)).unwrap()).unwrap();
    assert!(stored["apiKey"] == input["apiKey"]);
    assert!(!s.status().unwrap().to_string().contains("enc:dpapi"));
}

#[test]
fn malformed_settings_with_possible_tokens_are_never_duplicated() {
    let (_dir, s) = case();
    fs::create_dir(s.root()).unwrap();
    let file = s.root().join(SETTINGS);
    for data in [
        r#"{"apiKey":"test"#,
        r#"{"apiKey":"test","apiKey":""}"#,
        r#"{"apiKey":["test"]}"#,
    ] {
        fs::write(&file, data).unwrap();
        assert!(s.backup().is_err());
        assert!(s.settings().is_err());
        assert!(s.save_settings(&json!({"model":"new"})).is_err());
        assert!(!s.root().join("agent-settings.json.corrupt").exists());
        assert!(fs::read_to_string(&file).unwrap() == data);
        assert!(!s.backups().exists());
    }
}

#[cfg(feature = "macos-qa")]
fn no_plaintext(path: &std::path::Path, secret: &str) {
    if path.is_dir() {
        for item in fs::read_dir(path).unwrap() {
            no_plaintext(&item.unwrap().path(), secret);
        }
    } else {
        assert!(
            !fs::read(path)
                .unwrap()
                .windows(secret.len())
                .any(|b| b == secret.as_bytes())
        );
    }
}

#[cfg(feature = "macos-qa")]
#[test]
fn real_keychain_revisions_reject_slot_and_endpoint_tampering() {
    let (dir, s) = case();
    let seed = format!(
        "synthetic-{}",
        dir.path().file_name().unwrap().to_string_lossy()
    );
    let main = format!("{seed}-a");
    let backup = format!("{seed}-b");
    let saved = s
        .save_settings(&json!({
            "baseUrl":"https://a.invalid/v1","model":"a","apiKey":main,
            "fallbackBaseUrl":"https://a.invalid/v1","fallbackModel":"b","fallbackApiKey":backup
        }))
        .unwrap();
    assert!(saved["hasKey"] == true && saved["hasFallbackKey"] == true);
    assert!(!saved.to_string().contains(&seed));
    let path = s.root().join(SETTINGS);
    let file = fs::read(&path).unwrap();
    let original: serde_json::Value = serde_json::from_slice(&file).unwrap();
    for key in ["apiKey", "fallbackApiKey"] {
        assert!(
            original[key]
                .as_str()
                .unwrap()
                .starts_with("enc:keychain:v1:")
        );
    }
    let snapshot = s.backup().unwrap();
    assert!(
        s.save_settings(&json!({"baseUrl":"https://b.invalid"}))
            .is_err()
    );
    assert!(fs::read(&path).unwrap() == file);
    let mut forged = original.clone();
    forged["apiKey"] = original["fallbackApiKey"].clone();
    forged["fallbackBaseUrl"] = json!("https://b.invalid");
    fs::write(&path, forged.to_string()).unwrap();
    let rejected = s.settings().unwrap();
    assert!(rejected["apiKey"] == "" && rejected["fallbackApiKey"] == "");
    assert!(
        rejected["keyWarning"]
            .as_str()
            .unwrap()
            .contains("重新填写")
    );
    fs::write(&path, &file).unwrap();
    s.save_settings(&json!({"clearApiKey":true,"fallbackApiKey":format!("{seed}-new")}))
        .unwrap();
    let updated = s.settings().unwrap();
    assert!(updated["apiKey"] == "" && updated["fallbackApiKey"] == format!("{seed}-new"));
    let result = s.restore(snapshot["id"].as_str().unwrap()).unwrap();
    assert!(s.verify(result["before"].as_str().unwrap()).is_ok());
    let reopened = Store::new(s.root().to_owned(), s.backups().to_owned());
    let config = reopened.settings().unwrap();
    assert!(config["apiKey"] == main && config["fallbackApiKey"] == backup);
    assert!(
        !reopened
            .public_settings()
            .unwrap()
            .to_string()
            .contains(&seed)
    );
    assert!(!s.status().unwrap().to_string().contains(&seed));
    s.save_articles(&[json!({"title":"测试记录","summary":"合成内容"})], "测试")
        .unwrap();
    for ext in ["md", "csv", "json"] {
        s.export(None, &dir.path().join(format!("export.{ext}")))
            .unwrap();
    }
    no_plaintext(dir.path(), &seed);
}

#[cfg(feature = "macos-qa")]
#[test]
fn first_migration_seals_legacy_plaintext_before_snapshot() {
    let (dir, s) = case();
    fs::create_dir(s.root()).unwrap();
    let secret = format!(
        "synthetic-{}",
        dir.path().file_name().unwrap().to_string_lossy()
    );
    fs::write(
        s.root().join(SETTINGS),
        json!({
            "apiKey":secret, "baseUrl":"https://primary.invalid", "model":"test",
            "fallbackApiKey":"enc:dpapi:Zm9yZWlnbg==", "extra":42
        })
        .to_string(),
    )
    .unwrap();
    let report = s.migrate().unwrap();
    assert!(report["status"] == "partial");
    assert!(s.settings().unwrap()["apiKey"] == secret);
    assert!(s.verify(report["backupId"].as_str().unwrap()).is_ok());
    let raw: serde_json::Value =
        serde_json::from_slice(&fs::read(s.root().join(SETTINGS)).unwrap()).unwrap();
    assert!(raw["extra"] == 42 && raw["fallbackApiKey"] == "enc:dpapi:Zm9yZWlnbg==");
    assert!(!report.to_string().contains(&secret));
    no_plaintext(dir.path(), &secret);
}
