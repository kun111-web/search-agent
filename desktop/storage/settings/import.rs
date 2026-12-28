use super::{
    KEYS, Result, SETTINGS, Store, decrypt, encrypt, files, load, normalize, site_url, text,
};
use serde_json::{Value, json};
use std::{io::Read, path::Path};
use zeroize::Zeroizing;

// Only the fixed, single-quoted here-string in bundle/import-config.ps1.template
// is data. Never dispatch the file to a shell or interpret PowerShell expressions.
fn read_config(path: &Path) -> Result {
    const LIMIT: u64 = 1024 * 1024;
    files::safe(path)?;
    if !path.is_file() {
        return Err("未找到旧版配置，请选择 agent-settings.json 或 import-config.ps1。".into());
    }
    let mut data = Zeroizing::new(String::new());
    files::read(path)?
        .take(LIMIT + 1)
        .read_to_string(&mut data)
        .map_err(|_| "无法读取配置，请检查文件权限和 UTF-8 编码。")?;
    if data.len() as u64 > LIMIT {
        return Err("配置文件不能超过 1 MB。".into());
    }
    let input = data.trim_start_matches('\u{feff}');
    let body = match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("json") => input,
        Some(ext) if ext.eq_ignore_ascii_case("ps1") => {
            let (mut start, mut end, mut offset) = (None, None, 0);
            for line in input.split_inclusive('\n') {
                match line.trim_end() {
                    "$config = @'" if start.is_some() => {
                        return Err("旧版脚本有多个配置段。".into());
                    }
                    "$config = @'" => start = Some(offset + line.len()),
                    "'@" if start.is_some() && end.is_none() => end = Some(offset),
                    _ => {}
                }
                offset += line.len();
            }
            &input
                [start.ok_or("未找到旧版脚本的配置段。")?..end.ok_or("旧版脚本的配置段不完整。")?]
        }
        _ => return Err("请选择 JSON 配置或旧版 PS1 导入脚本。".into()),
    };
    #[cfg(target_os = "macos")]
    super::plain_keys(body.as_bytes())?;
    files::parse(body.as_bytes())
        .filter(Value::is_object)
        .ok_or_else(|| "配置 JSON 格式无效，未更改设置。".into())
}

impl Store {
    /// Keep the encrypted snapshot in the worker pipeline across confirmation.
    /// The file might change after selection, so never read it again on commit.
    pub fn prepare_api_import(
        path: &Path,
    ) -> Result<(String, impl FnOnce(&Store) -> Result + use<>)> {
        let source = read_config(path)?;
        let mut patch = json!({});
        let mut preview = Vec::new();
        let mut missing = Vec::new();
        let mut unreadable = Vec::new();
        for ((key, address, _), (role, model, format)) in KEYS.into_iter().zip([
            ("主模型", "model", "apiFormat"),
            ("备用模型", "fallbackModel", "fallbackApiFormat"),
        ]) {
            if [address, model, format, key].iter().any(|k| {
                source
                    .get(*k)
                    .is_some_and(|v| !v.is_string() && !v.is_null())
            }) {
                return Err(format!("{role}配置字段格式无效。"));
            }
            let base = text(&source[address]);
            let name = text(&source[model]);
            if base.is_empty() && name.is_empty() && text(&source[key]).is_empty() {
                continue;
            }
            let url = site_url(base)
                .filter(|u| u.query().is_none() && u.fragment().is_none())
                .ok_or_else(|| {
                    format!("{role}须使用无账户、密码、查询参数或片段的 HTTP(S) 地址。")
                })?;
            if name.is_empty() || name.chars().any(char::is_control) {
                return Err(format!("{role}名称为空或无效。"));
            }
            let protocol = match text(&source[format]) {
                "" | "chat" => "chat",
                "responses" => "responses",
                _ => return Err(format!("{role}接口格式无效。")),
            };
            let raw = text(&source[key]);
            let plain = Zeroizing::new(if raw.starts_with("enc:") {
                decrypt(&source[key], key, base).unwrap_or_default()
            } else {
                raw.to_owned()
            });
            let state = if plain.is_empty() {
                missing.push(role);
                unreadable.push(key);
                "缺少密钥或当前账户无法读取，请补填"
            } else {
                "含密钥"
            };
            preview.push(format!(
                "{role}  {}  {protocol}  {state}",
                url.origin().ascii_serialization()
            ));
            patch[address] = json!(base);
            patch[model] = json!(name);
            patch[format] = json!(protocol);
            // Keep foreign DPAPI data intact without treating it as a usable token.
            patch[key] = if plain.is_empty() && text(&source[key]).starts_with("enc:") {
                source[key].clone()
            } else {
                json!(encrypt(&plain, key, base)?)
            };
        }
        if preview.is_empty() {
            return Err("文件中没有可导入的 API 配置。".into());
        }
        let prompt = format!(
            "确认导入并保存以下 API 配置？\n{}\n\n仅从可信来源导入。将替换上述模型的配置及密钥，并刷新 API 表单。站点和采集参数不变。不会自动测试连接。",
            preview.join("\n")
        );
        Ok((prompt, move |store: &Store| {
            store.run(|_| {
                let (mut current, bad) = load(&store.root, SETTINGS, false)?;
                if bad {
                    return Err("当前设置文件损坏，已停止导入，请先检查原文件。".into());
                }
                for (key, address, _) in KEYS {
                    if !current[key].is_string() && !current[key].is_null() {
                        return Err("当前设置中的密钥格式无效，请修复后再导入".into());
                    }
                    let old = text(&current[key]);
                    if unreadable.contains(&key) && !old.is_empty() {
                        return Err("导入的密钥为空或无法读取，已保留当前设置。请手动补填或先明确清除对应密钥。".into());
                    }
                    if patch.get(key).is_some() && !unreadable.contains(&key)
                        && decrypt(&patch[key], key, text(&patch[address])).map(Zeroizing::new).is_none() {
                        return Err("无法访问待导入的密钥，原设置已保留。请检查权限后重试".into());
                    }
                    if patch.get(key).is_none() && !old.is_empty() && !old.starts_with("enc:") {
                        current[key] = json!(encrypt(old, key, text(&current[address]))?);
                    }
                }
                for (field, value) in patch.as_object().ok_or("配置格式异常")? {
                    current[field] = value.clone();
                }
                files::write_json(&store.root.join(SETTINGS), &current)?;
                let mut public = normalize(&current, true);
                if !missing.is_empty() {
                    public["importWarning"] = json!(format!("{}密钥为空或无法读取，请补填后保存。", missing.join("、")));
                }
                Ok(public)
            })
        }))
    }
}
