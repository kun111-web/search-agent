use search_agent::storage::Store;
use serde_json::json;
use std::fs;
use tempfile::TempDir;

fn case() -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let store = Store::new(dir.path().join("profile"), dir.path().join("backups"));
    (dir, store)
}

#[cfg(any(windows, all(target_os = "macos", feature = "macos-qa")))]
#[test]
fn template_confirmation_uses_one_snapshot_and_never_returns_keys() {
    let (dir, store) = case();
    let path = dir.path().join("import-config.ps1");
    let secret = dir.path().file_name().unwrap().to_str().unwrap();
    let old = json!({"baseUrl":"https://main.invalid/v1","apiFormat":"responses",
        "model":"a","apiKey":secret,"fallbackBaseUrl":"https://other.invalid/v1",
        "fallbackModel":"b","fallbackApiKey":format!("{secret}-2"),
        "defaultSites":[{"url":"https://example.invalid/"}],"batchSize":19,"ignore":secret});
    let script = format!("$config = @'\n{old}\n'@\nthrow 'This file must never execute'");
    fs::write(&path, format!("\u{feff}{script}")).unwrap();
    store.save_settings(&json!({"batchSize":4})).unwrap();
    let target = store.root().join("agent-settings.json");
    let before = fs::read(&target).unwrap();
    drop(Store::prepare_api_import(&path).unwrap());
    assert!(fs::read(&target).unwrap() == before);
    let (preview, apply) = Store::prepare_api_import(&path).unwrap();
    assert!(preview.contains("main.invalid") && preview.contains("other.invalid"));
    assert!(!preview.contains(secret));
    fs::write(&path, "not the approved file").unwrap();
    let public = apply(&store).unwrap();
    assert!(public["hasKey"] == true && public["hasFallbackKey"] == true);
    assert!(public["apiKey"] == "" && public["fallbackApiKey"] == "");
    assert!(!public.to_string().contains(secret));
    assert!(public["batchSize"] == 4 && public["defaultSites"] == json!([]));
    let raw = fs::read_to_string(&target).unwrap();
    assert!(!raw.contains(secret));
    let saved: serde_json::Value = serde_json::from_str(&raw).unwrap();
    for field in ["apiKey", "fallbackApiKey"] {
        #[cfg(windows)]
        assert!(saved[field].as_str().unwrap().starts_with("enc:dpapi:"));
        #[cfg(target_os = "macos")]
        assert!(
            saved[field]
                .as_str()
                .unwrap()
                .starts_with("enc:keychain:v1:")
        );
    }
    let (_other_dir, other) = case();
    let (_, import) = Store::prepare_api_import(&target).unwrap();
    import(&other).unwrap();
    let current = other.settings().unwrap();
    for field in [
        "apiKey",
        "fallbackApiKey",
        "model",
        "fallbackModel",
        "apiFormat",
    ] {
        assert!(current[field] == old[field]);
    }
    assert!(current["fallbackApiFormat"] == "chat");
}

#[test]
fn missing_or_unreadable_key_warns_without_reusing_previous_credentials() {
    let (dir, store) = case();
    let path = dir.path().join("agent-settings.json");
    let source = json!({"baseUrl":"https://new.invalid","model":"primary","apiKey":"enc:v1:djEw"});
    fs::write(&path, source.to_string()).unwrap();
    let (prompt, apply) = Store::prepare_api_import(&path).unwrap();
    assert!(prompt.contains("补填"));
    let result = apply(&store).unwrap();
    assert!(
        result["hasKey"] == false && result["importWarning"].as_str().unwrap().contains("补填")
    );
    assert!(store.settings().unwrap()["apiKey"] == "");
    let target = store.root().join("agent-settings.json");
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
    assert!(saved["apiKey"] == source["apiKey"]);
    let original =
        json!({"baseUrl":"https://old.invalid","model":"old","apiKey":"enc:v1:djEx"}).to_string();
    fs::write(&target, &original).unwrap();
    let (_, apply) = Store::prepare_api_import(&path).unwrap();
    assert!(apply(&store).is_err());
    assert!(fs::read_to_string(&target).unwrap() == original);
    fs::write(&target, "{").unwrap();
    let (_, apply) = Store::prepare_api_import(&path).unwrap();
    assert!(apply(&store).is_err());
    assert!(fs::read_to_string(&target).unwrap() == "{");
}

#[cfg(any(windows, all(target_os = "macos", feature = "macos-qa")))]
#[test]
fn absent_backup_preserves_the_existing_slot_and_protects_legacy_plaintext() {
    let (dir, store) = case();
    let file = dir.path().join("agent-settings.json");
    let target = store.root().join("agent-settings.json");
    let secret = dir.path().file_name().unwrap().to_str().unwrap();
    let backup = json!({"fallbackBaseUrl":"https://backup.invalid","fallbackModel":"b",
        "fallbackApiKey":secret,"fallbackApiFormat":"responses"});
    fs::create_dir_all(store.root()).unwrap();
    fs::write(&target, backup.to_string()).unwrap();
    fs::write(
        &file,
        json!({"baseUrl":"https://main.invalid","model":"a"}).to_string(),
    )
    .unwrap();
    let (_, apply) = Store::prepare_api_import(&file).unwrap();
    let public = apply(&store).unwrap();
    assert!(public["hasFallbackKey"] == true && public["hasKey"] == false);
    assert!(public["fallbackModel"] == "b" && public["fallbackApiFormat"] == "responses");
    assert!(store.settings().unwrap()["fallbackApiKey"] == secret);
    assert!(!fs::read_to_string(target).unwrap().contains(secret));
}

#[test]
fn only_the_template_data_block_and_valid_api_fields_are_accepted() {
    let (dir, _) = case();
    let path = dir.path().join("import-config.ps1");
    let block = "$config = @'\r\n{\"baseUrl\":\"https://local.invalid\",\"model\":\"a\"}\r\n'@";
    fs::write(
        &path,
        format!("throw 'never run'\r\n{block}\r\nthrow 'never run'"),
    )
    .unwrap();
    assert!(Store::prepare_api_import(&path).is_ok());
    for bad in [
        block.replace("$config", "$other"),
        block.replace("'@", ""),
        block.replace("@'", "@\""),
        format!("{block}\n{block}"),
        format!("echo {block}"),
    ] {
        fs::write(&path, bad).unwrap();
        assert!(Store::prepare_api_import(&path).is_err());
    }
    let path = dir.path().join("agent-settings.json");
    for bad in [
        json!({}),
        json!({"baseUrl":"https://bad.invalid/?key=redacted","model":"a"}),
        json!({"baseUrl":"file:///local","model":"a"}),
        json!({"baseUrl":"https://local.invalid","model":"a","apiKey":[]}),
        json!({"baseUrl":"https://local.invalid","model":"a","apiFormat":"unknown"}),
    ] {
        fs::write(&path, bad.to_string()).unwrap();
        assert!(Store::prepare_api_import(&path).is_err());
    }
}
