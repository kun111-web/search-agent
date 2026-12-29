use super::{Result, Store, files};
#[cfg(not(target_os = "macos"))]
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::path::Path;
use zeroize::Zeroizing;

mod import;
#[cfg(target_os = "macos")]
mod keychain;

const SETTINGS: &str = "agent-settings.json";
const KEYS: [(&str, &str, &str); 2] = [
    ("apiKey", "baseUrl", "clearApiKey"),
    ("fallbackApiKey", "fallbackBaseUrl", "clearFallbackApiKey"),
];
#[cfg(not(target_os = "macos"))]
const PREFIX: &str = "enc:dpapi:";

#[cfg(windows)]
fn dpapi(bytes: &[u8], protect: bool) -> Option<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    use zeroize::Zeroize;
    let source = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into().ok()?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: 输入只读且在调用期间有效。系统分配的输出仅在成功时访问，并由 LocalFree 释放。
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &source,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &source,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 || out.pbData.is_null() {
            return None;
        }
        let result = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let copy = result.to_vec();
        result.zeroize();
        LocalFree(out.pbData.cast());
        Some(copy)
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn dpapi(_: &[u8], _: bool) -> Option<Vec<u8>> {
    None
}

fn decrypt(value: &Value, field: &str, base: &str) -> Option<String> {
    if value.is_null() {
        return Some(String::new());
    }
    let raw = value.as_str()?.trim();
    if !raw.starts_with("enc:") {
        #[cfg(target_os = "macos")]
        if !raw.is_empty() {
            return None;
        }
        return Some(raw.to_owned());
    }
    #[cfg(target_os = "macos")]
    let plain = keychain::open(raw, field, base)?;
    #[cfg(not(target_os = "macos"))]
    let plain = {
        let _ = (field, base);
        let encoded = raw
            .strip_prefix(PREFIX)
            .or_else(|| raw.strip_prefix("enc:v1:"))?;
        let bytes = STANDARD.decode(encoded).ok()?;
        // 仅支持独立 DPAPI blob。Chromium v10/v11/v20 等封装保留原值，不访问浏览器密钥。
        if bytes.starts_with(b"v") {
            return None;
        }
        Zeroizing::new(dpapi(&bytes, false)?)
    };
    let key = std::str::from_utf8(&plain).ok()?.trim();
    (!key.is_empty()).then(|| key.to_owned())
}

fn encrypt(raw: &str, field: &str, base: &str) -> Result<String> {
    if raw.is_empty() {
        return Ok(String::new());
    }
    if raw.starts_with("enc:") {
        return Err("请输入密钥原文，不能直接填写加密数据".into());
    }
    #[cfg(target_os = "macos")]
    {
        keychain::seal(raw.as_bytes(), field, base)
            .ok_or_else(|| "无法使用 macOS 钥匙串加密，请检查权限和解锁状态。原配置已保留".into())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (field, base);
        let data = dpapi(raw.as_bytes(), true).ok_or("Windows 当前账户加密失败，原配置已保留")?;
        Ok(format!("{PREFIX}{}", STANDARD.encode(data)))
    }
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("").trim()
}
fn number(v: &Value, default: f64) -> f64 {
    v.as_f64()
        .or_else(|| text(v).parse().ok())
        .filter(|n| n.is_finite())
        .unwrap_or(default)
}

fn site_url(address: &str) -> Option<url::Url> {
    let (scheme, rest) = address.split_once("://")?;
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
        || rest.starts_with('/')
        || address.contains('\\')
        || address.chars().any(char::is_control)
    {
        return None;
    }
    let parsed = url::Url::parse(address).ok()?;
    (parsed.has_host() && parsed.username().is_empty() && parsed.password().is_none())
        .then_some(parsed)
}

fn default_sites(raw: &Value) -> Result<Vec<Value>> {
    let Some(sites) = raw.get("defaultSites") else {
        return Ok(Vec::new());
    };
    let sites = sites.as_array().ok_or("默认站点格式无效")?;
    if sites.len() > 2 {
        return Err("最多可保存两个默认站点".into());
    }
    let mut result = Vec::<Value>::new();
    for site in sites {
        let url = site_url(text(&site["url"]))
            .ok_or("默认站点应为不含账户及密码的 HTTP 或 HTTPS 地址")?;
        if !result.iter().any(|v| v["url"] == url.as_str()) {
            result.push(json!({"url":url.as_str(),"label":text(&site["label"])}));
        }
    }
    Ok(result)
}

fn normalize(raw: &Value, public: bool) -> Value {
    let mut settings = json!({});
    settings["autoCheckUpdates"] = json!(raw["autoCheckUpdates"].as_bool().unwrap_or(true));
    settings["defaultSites"] = Value::Array(default_sites(raw).unwrap_or_default());
    for f in ["baseUrl", "model", "fallbackBaseUrl", "fallbackModel"] {
        settings[f] = json!(text(&raw[f]));
    }
    for f in ["apiFormat", "fallbackApiFormat"] {
        settings[f] = json!(if text(&raw[f]) == "responses" {
            "responses"
        } else {
            "chat"
        });
    }
    for (f, default, limit) in [("maxMinutes", 0., 1440.), ("refreshSeconds", 45., 3600.)] {
        let n = number(&raw[f], default).clamp(0., limit);
        settings[f] = if n.fract() == 0. {
            json!(n as u64)
        } else {
            json!(n)
        };
    }
    let size = number(&raw["batchSize"], 8.);
    settings["batchSize"] = json!(if size == 0. {
        8
    } else {
        size.round().clamp(1., 32.) as u8
    });
    let mut warnings = vec![];
    for (k, address, _) in KEYS {
        let name = if k == "apiKey" {
            "主模型"
        } else {
            "备用模型"
        };
        let value = Zeroizing::new(decrypt(&raw[k], k, text(&raw[address])).unwrap_or_else(|| {
            warnings.push(format!(
                "{name}密钥无法由当前账户直接读取，已保留原密文，请重新填写"
            ));
            String::new()
        }));
        settings[if k == "apiKey" {
            "hasKey"
        } else {
            "hasFallbackKey"
        }] = json!(!value.is_empty());
        settings[k] = if public {
            json!("")
        } else {
            Value::String(value.to_string())
        };
    }
    settings["keyWarning"] = json!(warnings.join("。"));
    settings
}

#[cfg(target_os = "macos")]
fn plain_keys(bytes: &[u8]) -> Result<bool> {
    // A Value would collapse duplicate properties. Reject ambiguous credentials
    // instead of copying a hidden plaintext value into a backup or .corrupt file.
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Fields {
        api_key: Option<String>,
        fallback_api_key: Option<String>,
    }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    match serde_json::from_slice::<Fields>(bytes) {
        Ok(keys) => Ok([keys.api_key, keys.fallback_api_key]
            .into_iter()
            .flatten()
            .any(|v| !v.trim().is_empty() && !v.trim().starts_with("enc:"))),
        Err(_)
            if std::str::from_utf8(bytes)
                .is_ok_and(|s| !s.contains('\\') && !s.to_ascii_lowercase().contains("key")) =>
        {
            Ok(false)
        }
        Err(_) => Err(
            "设置损坏或密钥字段重复，可能包含明文密钥。已保留原件并停止复制，请先修复或移走该文件"
                .into(),
        ),
    }
}

#[cfg(target_os = "macos")]
pub(super) fn check_copy(bytes: &[u8]) -> Result<()> {
    if plain_keys(bytes)? {
        return Err("检测到未保护的旧密钥，已停止复制。请通过设置页确认导入，再创建新备份".into());
    }
    Ok(())
}

// Upgrade only the explicitly selected, writable profile. Never alter a chosen
// import file or an immutable snapshot. All credentials must seal successfully
// before the first byte is written.
#[cfg(target_os = "macos")]
pub(super) fn protect_profile(root: &Path) -> Result<()> {
    let path = root.join(SETTINGS);
    let Some(bytes) = files::get(&path)?.map(Zeroizing::new) else {
        return Ok(());
    };
    if !plain_keys(&bytes)? {
        return Ok(());
    }
    let mut obj = files::parse(&bytes)
        .filter(Value::is_object)
        .ok_or("设置文件损坏，已保留原件")?;
    for (key, addr, _) in KEYS {
        let raw = text(&obj[key]);
        if !raw.is_empty() && !raw.starts_with("enc:") {
            obj[key] = json!(encrypt(raw, key, text(&obj[addr]))?);
        }
    }
    if files::get(&path)?.map(Zeroizing::new).as_deref() != Some(&*bytes) {
        return Err("保护旧密钥时设置发生变化，请核对原文件后重试".into());
    }
    files::write_json(&path, &obj)
}

// 首次发现损坏时保留原字节。后续不同的损坏文件先额外留存，再允许用户保存新值。
fn load(root: &Path, name: &str, retain: bool) -> Result<(Value, bool)> {
    let Some(bytes) = files::get(&root.join(name))? else {
        return Ok((json!({}), false));
    };
    if let Some(obj) = files::parse(&bytes).filter(Value::is_object) {
        #[cfg(target_os = "macos")]
        if name == SETTINGS {
            plain_keys(&bytes)?;
        }
        return Ok((obj, false));
    }
    if retain {
        #[cfg(target_os = "macos")]
        if name == SETTINGS {
            check_copy(&bytes)?;
        }
        let mut dest = root.join(format!("{name}.corrupt"));
        if let Some(existing) = files::get(&dest)?
            && existing != bytes
        {
            use sha2::{Digest, Sha256};
            dest = root.join(format!("{name}.corrupt-{:x}", Sha256::digest(&bytes)));
        }
        if !files::exists(&dest)? {
            files::write_bytes(&dest, &bytes)?;
        }
    }
    Ok((json!({}), true))
}

pub(super) fn inspect(root: &Path) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    for name in [
        SETTINGS,
        "browser-session.json",
        "orb-panel.json",
        "filter-cache.json",
    ] {
        let (obj, bad) = load(root, name, false)?;
        if bad {
            warnings.push(format!("{name} 格式损坏，原件已保留。请检查文件或重新配置"));
        }
        if name == SETTINGS {
            if let Err(warning) = default_sites(&obj) {
                warnings.push(warning);
            }
            let s = normalize(&obj, true);
            if !text(&s["keyWarning"]).is_empty() {
                warnings.push(text(&s["keyWarning"]).to_owned());
            }
        }
    }
    Ok(warnings)
}

fn session(raw: &Value) -> Value {
    let mut tabs = vec![];
    let active = raw["activeIndex"].as_u64().unwrap_or_default() as usize;
    let mut index = 0;
    for (i, entry) in raw["tabs"].as_array().into_iter().flatten().enumerate() {
        let address = text(&entry["url"]);
        if site_url(address).is_none() {
            continue;
        }
        if i <= active {
            index = tabs.len();
        }
        tabs.push(json!({"url":address,"title":text(&entry["title"])}));
        if tabs.len() == 30 {
            break;
        }
    }
    json!({"tabs":tabs,"activeIndex":index,"collectorOpen":raw["collectorOpen"].as_bool().unwrap_or(false)})
}

fn panel(raw: &Value) -> Value {
    let dim = |k: &str, min: f64, default: f64| {
        let val = number(&raw[k], default);
        (if val == 0. { default } else { val })
            .round()
            .clamp(min, 4000.) as u32
    };
    let scale = number(&raw["fontScale"], 1.);
    let panel = json!({"width":dim("width",220.,300.),"height":dim("height",150.,260.),
        "fontScale":((if scale==0.{1.}else{scale}).clamp(0.85,2.)*100.).round()/100.});
    #[cfg(target_os = "macos")]
    let panel = {
        let mut panel = panel;
        let valid = |k: &str| {
            raw[k]
                .as_f64()
                .filter(|v| v.is_finite() && v.abs() <= 1_000_000.)
        };
        if let (Some(x), Some(y)) = (valid("x"), valid("y")) {
            panel["x"] = json!(x);
            panel["y"] = json!(y);
        }
        panel
    };
    panel
}

impl Store {
    fn config(&self, public: bool) -> Result {
        self.run(|_| {
            #[cfg(target_os = "macos")]
            protect_profile(&self.root)?;
            let (obj, bad) = load(&self.root, SETTINGS, true)?;
            let mut settings = normalize(&obj, public);
            if bad {
                settings["keyWarning"] =
                    json!("配置格式损坏，已保留原件和副本，请检查设置后重新保存");
            }
            Ok(settings)
        })
    }

    /// 仅供可信模型客户端使用。切勿写日志或作为 IPC 响应。
    pub fn settings(&self) -> Result {
        self.config(false)
    }
    pub fn public_settings(&self) -> Result {
        self.config(true)
    }
    pub fn save_settings(&self, partial: &Value) -> Result {
        self.run(|_| {
            let (old, _) = load(&self.root, SETTINGS, true)?;
            let mut next = old.clone();
            if partial.get("defaultSites").is_some() {
                next["defaultSites"] = Value::Array(default_sites(partial)?);
            }
            for f in [
                "baseUrl",
                "model",
                "fallbackBaseUrl",
                "fallbackModel",
                "apiFormat",
                "fallbackApiFormat",
                "maxMinutes",
                "refreshSeconds",
                "batchSize",
                "autoCheckUpdates",
            ] {
                if let Some(v) = partial.get(f) {
                    next[f] = v.clone();
                }
            }
            for (k, address, clear) in KEYS {
                let fresh = text(&partial[k]);
                if !old[k].is_null()
                    && !old[k].is_string()
                    && fresh.is_empty()
                    && partial[clear] != true
                {
                    return Err("旧密钥格式错误，请重新填写或明确清除对应密钥".into());
                }
                if partial[clear] == true {
                    next[k] = json!("");
                } else if !fresh.is_empty() {
                    next[k] = json!(encrypt(fresh, k, text(&next[address]))?);
                } else if !text(&old[k]).is_empty() {
                    if text(&old[address]) != text(&next[address]) {
                        return Err("更换模型接口地址请重新输入对应密钥，或先明确清除旧密钥".into());
                    }
                    if !text(&old[k]).starts_with("enc:") {
                        next[k] = json!(encrypt(text(&old[k]), k, text(&old[address]))?);
                    }
                }
            }
            let public = normalize(&next, true);
            for (k, v) in public.as_object().ok_or("配置格式异常")? {
                if !matches!(
                    k.as_str(),
                    "apiKey"
                        | "fallbackApiKey"
                        | "hasKey"
                        | "hasFallbackKey"
                        | "keyWarning"
                        | "defaultSites"
                ) {
                    next[k] = v.clone();
                }
            }
            files::write_json(&self.root.join(SETTINGS), &next)?;
            Ok(public)
        })
    }

    fn preference(
        &self,
        name: &str,
        input: Option<&Value>,
        normalize: fn(&Value) -> Value,
    ) -> Result {
        self.run(|_| {
            let (raw, _) = load(&self.root, name, true)?;
            if let Some(input) = input {
                let map = input.as_object().ok_or("设置内容格式不正确")?;
                let mut next = raw.clone();
                for (k, v) in map {
                    next[k] = v.clone();
                }
                let normalized = normalize(&next);
                // 会话和面板共用界面定时器，只覆盖明确管理的字段，避免焦点变化引发冗余刷盘。
                let mut stored = raw.clone();
                for (k, v) in normalized.as_object().ok_or("偏好格式无效")? {
                    stored[k] = v.clone();
                }
                if stored != raw {
                    files::write_json(&self.root.join(name), &stored)?;
                }
                return Ok(normalized);
            }
            Ok(normalize(&raw))
        })
    }
    pub fn read_session(&self) -> Result {
        self.preference("browser-session.json", None, session)
    }
    pub fn save_session(&self, value: &Value) -> Result {
        self.preference("browser-session.json", Some(value), session)
    }
    pub fn read_panel(&self) -> Result {
        self.preference("orb-panel.json", None, panel)
    }
    pub fn save_panel(&self, value: &Value) -> Result {
        self.preference("orb-panel.json", Some(value), panel)
    }
    pub fn read_cache(&self) -> Result {
        self.run(|_| {
            let (obj, _) = load(&self.root, "filter-cache.json", true)?;
            Ok(if obj["entries"].is_array() {
                obj
            } else {
                json!({"entries":[]})
            })
        })
    }
    pub fn save_cache(&self, payload: &Value) -> Result {
        self.run(|_| {
            if !payload["entries"].is_array() {
                return Err("缓存格式无效".into());
            }
            files::write_json(&self.root.join("filter-cache.json"), payload)?;
            Ok(json!({"ok":true}))
        })
    }
    // Preserve the 0.2.37 array of ordered [key, verdict] pairs, including
    // null rejections. Serialize borrowed rows directly on the disk worker.
    pub(crate) fn save_verdicts(&self, map: &indexmap::IndexMap<String, Value>) -> Result {
        #[derive(serde::Serialize)]
        struct Snapshot<'a> {
            entries: Vec<(&'a String, &'a Value)>,
        }
        let data = serde_json::to_vec(&Snapshot {
            entries: map.iter().collect(),
        })
        .map_err(|_| "判定缓存序列化失败")?;
        self.run(|_| {
            files::write_bytes(&self.root.join("filter-cache.json"), &data)?;
            Ok(json!({"ok":true}))
        })
    }
}
