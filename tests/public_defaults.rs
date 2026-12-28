use search_agent::storage::Store;

#[test]
fn new_profile_has_no_provider_secrets_sites_or_history() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::new(temp.path().join("profile"), temp.path().join("backups"));
    for settings in [store.settings().unwrap(), store.public_settings().unwrap()] {
        for key in [
            "baseUrl",
            "model",
            "apiKey",
            "fallbackBaseUrl",
            "fallbackModel",
            "fallbackApiKey",
        ] {
            assert!(settings[key] == "", "unexpected default for {key}");
        }
        assert!(settings["hasKey"] == false && settings["hasFallbackKey"] == false);
        assert!(settings["defaultSites"] == serde_json::json!([]));
    }
    assert!(!store.root().join("agent-settings.json").exists());
    assert!(store.list_days().unwrap().as_array().unwrap().is_empty());
}
