use super::{Result, Store, archive, files};
use chrono::{Local, TimeZone};
use serde_json::{Value, json};
use std::{
    io::{BufWriter, Write},
    path::Path,
};

fn text(item: &Value, k: &str) -> String {
    match &item[k] {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

fn local(item: &Value) -> String {
    let ms = archive::saved_ms(&item["savedAt"]);
    if ms != 0
        && let Some(t) = Local.timestamp_millis_opt(ms).single()
    {
        return t.format("%Y-%m-%d %H:%M:%S").to_string();
    }
    text(item, "savedAt")
}

fn csv(mut value: String) -> String {
    if value.trim_start().starts_with(['=', '+', '-', '@']) || value.starts_with(['\t', '\r', '\n'])
    {
        value.insert(0, '\'');
    }
    if value.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}

fn value(item: &Value, field: &str) -> String {
    if field == "savedAt" {
        local(item)
    } else {
        text(item, field)
    }
}
const FIELDS: [(&str, &str); 11] = [
    ("time", "时间"),
    ("title", "标题"),
    ("summary", "摘要"),
    ("raw", "采集原文"),
    ("match", "命中理由"),
    ("source", "来源"),
    ("requirement", "筛选要求"),
    ("pageUrl", "来源页面"),
    ("savedAt", "入库时间"),
    ("origin", "采集来源"),
    ("ts", "时间戳"),
];
fn flat(s: &str) -> String {
    s.lines().map(str::trim).collect::<Vec<_>>().join(" ")
}

fn markdown(item: &Value, n: usize) -> String {
    let title = flat(&text(item, "title"));
    let mut lines = vec![format!(
        "### {n}. {}\n",
        if title.is_empty() {
            "未命名"
        } else {
            &title
        }
    )];
    for (field, label) in FIELDS {
        if matches!(field, "title" | "summary" | "raw") {
            continue;
        }
        let val = flat(&value(item, field));
        if !val.is_empty() {
            lines.push(format!("- {label}：{val}"));
        }
    }
    let summary = text(item, "summary");
    let raw = text(item, "raw");
    if !summary.is_empty() {
        lines.push(format!("\n{summary}"));
    }
    if !raw.is_empty() && raw != summary {
        lines.push(String::new());
        lines.extend(raw.lines().map(|line| format!("> {line}")));
    }
    lines.join("\n") + "\n\n"
}

fn canonical(path: &Path) -> Result<std::path::PathBuf> {
    let resolved = path.canonicalize().map_err(files::error)?;
    #[cfg(windows)]
    let resolved = std::path::PathBuf::from(resolved.to_string_lossy().to_lowercase());
    Ok(resolved)
}

fn validate(store: &Store, path: &Path) -> Result<String> {
    if !path.is_absolute()
        || path
            .file_name()
            .is_none_or(|name| name.to_string_lossy().contains(':'))
    {
        return Err("请在保存对话框中选择普通文件".into());
    }
    files::safe(path)?;
    let parent = canonical(path.parent().ok_or("请选择导出目录")?)?;
    for dir in [store.root(), store.backups()] {
        if files::exists(dir)? && parent.starts_with(canonical(dir)?) {
            return Err("导出文件不能覆盖数据目录或备份目录，请另选保存位置".into());
        }
    }
    let fmt = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(fmt.as_str(), "csv" | "md" | "json") {
        return Err("导出文件请选择 .md、.csv 或 .json 格式".into());
    }
    Ok(fmt)
}

fn write_day(
    mut out: impl Write,
    fmt: &str,
    date: &str,
    items: &[Value],
    first: bool,
) -> Result<()> {
    if fmt == "json" {
        if !first {
            writeln!(out, ",").map_err(files::error)?;
        }
        write!(out, "{{\"date\":\"{date}\",\"items\":").map_err(files::error)?;
        serde_json::to_writer(&mut out, items).map_err(|_| "导出 JSON 失败，请检查磁盘空间")?;
        write!(out, "}}").map_err(files::error)?;
        return Ok(());
    }
    if fmt == "md" {
        write!(out, "---\n\n## {date} · {} 篇\n\n", items.len()).map_err(files::error)?;
    }
    for (i, item) in items.iter().enumerate() {
        if fmt == "csv" {
            let values = FIELDS.map(|(k, _)| csv(value(item, k))).join(",");
            write!(out, "{date},{values}\r\n")
        } else {
            write!(out, "{}", markdown(item, i + 1))
        }
        .map_err(files::error)?;
    }
    Ok(())
}

fn header(fmt: &str, scope: &str, n: usize, count: u64) -> String {
    let now = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    match fmt {
        "csv" => format!(
            "\u{feff}日期,{}\r\n",
            FIELDS.map(|(_, label)| label).join(",")
        ),
        "json" => format!(
            "{{\"exportedAt\":\"{now}\",\"scope\":\"{scope}\",\"dayCount\":{n},\"itemCount\":{count},\"days\":[\n"
        ),
        _ => {
            format!("# 采集归档\n\n- 导出时间：{now}\n- 范围：{scope}\n- 共 {n} 天、{count} 篇\n\n")
        }
    }
}

impl Store {
    /// 目标来自本机保存对话框。逐日写入同目录临时文件，导出失败时保留已有目标。
    pub fn export(&self, date: Option<&str>, path: &Path) -> Result {
        self.run(|cache| {
            let fmt = validate(self, path)?;
            let date = date.filter(|value| !value.is_empty());
            let mut selected = date.map(|d| archive::day(self.root(), d)).transpose()?;
            let days = if let Some(single) = selected.as_ref() {
                if single.items.is_empty() {
                    vec![]
                } else {
                    vec![json!({"date":date,"count":single.items.len()})]
                }
            } else {
                archive::list(self.root(), cache)?
            };
            if days.is_empty() {
                return Err("指定范围内没有可导出的归档".into());
            }
            let count = days.iter().filter_map(|v| v["count"].as_u64()).sum::<u64>();
            let prefix = header(&fmt, date.unwrap_or("全部"), days.len(), count);
            files::atomic(path, |file| {
                let mut out = BufWriter::new(file);
                out.write_all(prefix.as_bytes()).map_err(files::error)?;
                for (idx, entry) in days.iter().enumerate() {
                    let date = entry["date"].as_str().ok_or("日期格式错误")?;
                    let items = match selected.take() {
                        Some(day) => day.items,
                        None => archive::day(self.root(), date)?.items,
                    };
                    if items.len() != entry["count"].as_u64().unwrap_or_default() as usize {
                        return Err("归档已变化，请刷新后重试".into());
                    }
                    write_day(&mut out, &fmt, date, &items, idx == 0)?;
                }
                if fmt == "json" {
                    writeln!(out, "\n]}}").map_err(files::error)?;
                }
                out.flush().map_err(files::error)
            })?;
            Ok(json!({"ok":true,"path":path,"itemCount":count,"dayCount":days.len()}))
        })
    }
}
