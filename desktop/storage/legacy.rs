//! Electron 使用 JS UTF-16 截取标题，JSON.stringify 可能把最后一个码元
//! 单独写成 \ud83d。只修复用于读取的副本，原始文件和备份始终按字节处理。
use super::files;
use serde_json::Value;

fn escape(src: &[u8]) -> Option<u16> {
    let digits = src.strip_prefix(br"\u")?.get(..4)?;
    if !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    u16::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}

// 跳过成对的反斜线和正确的代理对，不把 "\\ud83d" 这种字面文本当作转义。
fn broken(src: &[u8]) -> Vec<(usize, u16)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < src.len() {
        if src[i] != b'\\' {
            i += 1;
            continue;
        }
        let Some(code) = escape(&src[i..]) else {
            i += 2;
            continue;
        };
        if (0xd800..=0xdbff).contains(&code)
            && matches!(escape(&src[i + 6..]), Some(0xdc00..=0xdfff))
        {
            i += 12;
            continue;
        }
        if (0xd800..=0xdfff).contains(&code) {
            out.push((i, code));
        }
        i += 6;
    }
    out
}

fn recover_title(row: &mut Value, marked: &Value) {
    // 只在精确符合旧版 filter.js 中 text.slice(0,40) 且高代理项相同时补全原文字符。
    // 第二份解析结果仅用来标出原来的孤立代理项，不改动标题内本来就有的 U+FFFD。
    let (Some(title), Some(raw), Some(probe)) = (
        row["title"].as_str(),
        row["raw"].as_str(),
        marked["title"].as_str(),
    ) else {
        return;
    };
    let Some(prefix) = title.strip_suffix('\u{fffd}') else {
        return;
    };
    let Some(marker) = probe
        .strip_prefix(prefix)
        .and_then(|tail| tail.chars().next())
    else {
        return;
    };
    if prefix.encode_utf16().count() != 39 || !(0xe000..=0xe3ff).contains(&(marker as u32)) {
        return;
    }
    let Some(next) = raw
        .strip_prefix(prefix)
        .and_then(|tail| tail.chars().next())
    else {
        return;
    };
    let mut pair = [0; 2];
    if next.encode_utf16(&mut pair).len() == 2 && u32::from(pair[0]) + 0x800 == marker as u32 {
        row["title"] = Value::String(format!("{prefix}{next}"));
    }
}

pub(super) fn parse(src: &[u8]) -> Option<(Value, usize)> {
    if let Some(row) = files::parse(src) {
        return Some((row, 0));
    }
    let orphans = broken(src);
    if orphans.is_empty() {
        return None;
    }
    let mut bytes = src.to_vec();
    for (i, _) in &orphans {
        bytes[*i..*i + 6].copy_from_slice(br"\ufffd");
    }
    let mut value = files::parse(&bytes)?;
    for (i, code) in &orphans {
        // 仅在内存中将 0xd800..=0xdfff 暂时映射到私用区，标记具体被截断的码元。
        bytes[*i + 2..*i + 6].copy_from_slice(format!("{:04x}", code + 0x800).as_bytes());
    }
    if let Some(marked) = files::parse(&bytes) {
        recover_title(&mut value, &marked);
        if let (Some(rows), Some(probes)) = (
            value.get_mut("items").and_then(Value::as_array_mut),
            marked["items"].as_array(),
        ) {
            for (row, probe) in rows.iter_mut().zip(probes) {
                recover_title(row, probe);
            }
        }
    }
    Some((value, orphans.len()))
}
