use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs, io,
    os::windows::fs::MetadataExt,
    path::{Component, Path, PathBuf, Prefix},
};

pub const APP: &str = "Search Agent.exe";
pub const UNINSTALL: &str = "Uninstall Search Agent.exe";
pub const LEGACY: &str = "0.2.37";
pub type Files = BTreeMap<String, String>;

// Check PE resources as well as the installed digests. Reading these fields does
// not execute application code or load its dependencies.
pub fn verify_pe(path: &Path, version: &str) -> Result<()> {
    use std::ptr::null_mut;
    use windows::core::HSTRING;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };
    check_path(path)?;
    let name = HSTRING::from(path.as_os_str());
    let size = unsafe { GetFileVersionInfoSizeW(name.as_ptr(), null_mut()) };
    ensure!((1..=1_048_576).contains(&size), "无法确认程序版本");
    let mut data = vec![0u8; size as usize];
    ensure!(
        unsafe { GetFileVersionInfoW(name.as_ptr(), 0, size, data.as_mut_ptr().cast()) } != 0,
        "程序版本信息不可用"
    );
    let read = |key: &str, bytes: bool| -> Result<&[u8]> {
        let mut out = null_mut();
        let mut len = 0;
        let query = HSTRING::from(key);
        let result =
            unsafe { VerQueryValueW(data.as_ptr().cast(), query.as_ptr(), &mut out, &mut len) };
        ensure!(result != 0 && !out.is_null(), "缺少程序身份信息");
        let start = (out as usize)
            .checked_sub(data.as_ptr() as usize)
            .context("程序版本数据无效")?;
        let end = start.saturating_add(len as usize * if bytes { 1 } else { 2 });
        data.get(start..end).context("程序版本数据范围无效")
    };
    let lang = read(r"\VarFileInfo\Translation", true)?;
    ensure!(lang.len() >= 4, "未找到程序版本语言信息");
    let prefix = format!(
        r"\StringFileInfo\{:04X}{:04X}",
        u16::from_le_bytes([lang[0], lang[1]]),
        u16::from_le_bytes([lang[2], lang[3]])
    );
    for (field, expected) in [("ProductName", "Search Agent"), ("ProductVersion", version)] {
        let val = read(&format!(r"{prefix}\{field}"), false)?;
        ensure!(
            val.chunks_exact(2)
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
                .take_while(|c| *c != 0)
                .eq(expected.encode_utf16()),
            "程序名称或版本与安装记录不符"
        );
    }
    Ok(())
}

pub fn hash(path: &Path) -> Result<String> {
    check_path(path)?;
    let mut digest = Sha256::new();
    let mut file = fs::File::open(path).context("无法读取程序文件，请确认文件未被占用")?;
    io::copy(&mut file, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

pub fn check_path(path: &Path) -> Result<()> {
    // Never cross a junction/symlink. Avoid normalizing parent components out of the input.
    let raw = path.to_str().context("目录不是有效的 Unicode 路径")?;
    ensure!(
        matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
            && path.is_absolute(),
        "请选择本地磁盘上的绝对路径"
    );
    ensure!(
        !raw[2..].contains([':', '"', '/', '*', '?', '<', '>', '|'])
            && !raw.chars().any(char::is_control)
            && !raw.split('\\').any(|s| s.ends_with([' ', '.'])),
        "路径中存在不安全的字符或相对路径"
    );
    let mut p = PathBuf::new();
    for c in path.components() {
        p.push(c);
        if !matches!(c, Component::Normal(_)) {
            continue;
        }
        match fs::symlink_metadata(&p) {
            Ok(meta) => ensure!(
                meta.file_attributes() & 0x400 == 0,
                "目录或文件包含链接或重解析点，已停止安装"
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(e).context("无法核对目录属性"),
        }
    }
    Ok(())
}
pub fn same(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().trim_end_matches('\\').to_lowercase()
        == b.to_string_lossy().trim_end_matches('\\').to_lowercase()
}
pub fn under(a: &Path, parent: &Path) -> bool {
    PathBuf::from(a.to_string_lossy().to_lowercase())
        .starts_with(parent.to_string_lossy().to_lowercase())
}
pub fn rust_files(app: &str, uninstall: &str) -> Result<Files> {
    ensure!(
        [app, uninstall]
            .iter()
            .all(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())),
        "新版程序文件校验信息不完整"
    );
    Ok(BTreeMap::from([
        (APP.into(), app.into()),
        (UNINSTALL.into(), uninstall.into()),
    ]))
}
pub fn verify_files(root: &Path, files: &Files) -> Result<()> {
    for (name, expected) in files {
        ensure!(
            &hash(&root.join(name))? == expected,
            "文件 {name} 校验不符。已停止自动更新，请检查旧版安装是否完整。"
        );
    }
    Ok(())
}
pub fn parse_uninstall(command: &str, args: &str) -> Result<PathBuf> {
    let exe = command
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix(&format!("\"{args}")))
        .context("卸载命令或参数无法核实")?;
    let path = PathBuf::from(exe);
    check_path(&path)?;
    ensure!(
        path.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(UNINSTALL)),
        "卸载器文件名不匹配"
    );
    Ok(path.parent().context("缺少安装路径")?.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_uninstaller() {
        let cmd = r#""C:\Programs\Search Agent\Uninstall Search Agent.exe" /currentuser"#;
        assert!(parse_uninstall(cmd, " /currentuser").is_ok());
        for bad in [
            cmd.replace("currentuser", "allusers"),
            format!("{cmd} --delete-app-data"),
            cmd.replace("Programs", r"Programs\.."),
            cmd.replace("Uninstall", "Other"),
            cmd.replace(r"C:", r"\\host\share"),
            cmd.replace("Search Agent.exe", "Search Agent.exe:alt"),
        ] {
            assert!(parse_uninstall(&bad, " /currentuser").is_err());
        }
    }
}
