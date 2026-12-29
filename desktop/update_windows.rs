//! Apply only the signed payload selected for this running executable.
use anyhow::{Context, Result, ensure};
use search_agent::{
    storage::Store,
    updates::{Kind, Package},
};
use std::{fs, io::Write, path::Path, process::Command};
use winreg::{RegKey, enums::*};

const PRODUCT: &str = r"Software\512246b6-27f9-4a77-ab66-748d66b28e6e";

fn classify(exe: &Path, installed: Option<&Path>) -> Result<Kind> {
    let dir = exe.parent().context("无法确定程序目录")?;
    if let Some(location) = installed
        && fs::canonicalize(location).ok().as_ref() == Some(&fs::canonicalize(dir)?)
    {
        ensure!(
            exe.file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("Search Agent.exe")),
            "请从已安装的快捷方式启动再更新"
        );
        return Ok(Kind::Setup);
    }
    ensure!(
        !dir.join("Uninstall Search Agent.exe").try_exists()?,
        "安装记录不完整，请使用安装包修复"
    );
    Ok(Kind::Portable)
}

pub fn kind() -> Result<Kind> {
    let exe = std::env::current_exe()?;
    let location = match RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(PRODUCT, KEY_READ | KEY_WOW64_64KEY)
    {
        Ok(key) => {
            let id: String = key.get_value("AppId")?;
            ensure!(id == "com.searchagent.desktop.rust", "安装记录不匹配");
            Some(std::path::PathBuf::from(
                key.get_value::<String, _>("InstallLocation")?,
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    classify(&exe, location.as_deref())
}

// The installed build uses the installer's existing verified backup, registry
// identity checks, smoke launch and rollback. It only accepts an actual upgrade.
fn setup(package: Package) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut file = tempfile::Builder::new()
        .prefix("Search-Agent-")
        .suffix(".exe")
        .tempfile()?;
    file.write_all(package.bytes())?;
    file.as_file().sync_all()?;
    let path = file.into_temp_path();
    let _lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)?;
    ensure!(package.matches(&fs::read(&path)?), "安装包校验失败");
    Command::new(&path)
        .arg("/UPDATE")
        .spawn()
        .context("无法启动更新程序")?;
    Ok(())
}

// Keep the original executable until the new copy has passed its protected
// startup check. Moving it aside also preserves the user's existing shortcut.
fn replace(
    exe: &Path,
    staged: &Path,
    previous: &Path,
    launch: impl FnOnce() -> Result<()>,
) -> Result<()> {
    ensure!(!previous.try_exists()?, "备份路径已占用");
    fs::rename(exe, previous).context("无法移动当前程序，请检查目录写入权限")?;
    if let Err(err) = fs::rename(staged, exe) {
        fs::rename(previous, exe).context("请从更新目录恢复旧程序")?;
        return Err(err.into());
    }
    if let Err(err) = launch() {
        fs::rename(exe, staged)?;
        fs::rename(previous, exe).context("请从更新目录恢复旧程序")?;
        return Err(err);
    }
    Ok(())
}

pub fn install(package: Package, store: &Store, guard: Option<fs::File>) -> Result<()> {
    ensure!(
        kind()? == package.kind(),
        "运行位置已变化，请重新启动后更新"
    );
    if package.kind() == Kind::Setup {
        drop(guard);
        return setup(package);
    }
    let exe = std::env::current_exe()?;
    let dir = exe.parent().context("无法确定程序目录")?;
    let temp = tempfile::Builder::new()
        .prefix(".search-agent-")
        .tempdir_in(dir)
        .context("当前目录不可写，请将便携版放到可写目录")?;
    let staged = temp.path().join("new.exe");
    let old = temp.path().join("previous.exe");
    fs::write(&staged, package.bytes())?;
    ensure!(package.matches(&fs::read(&staged)?), "程序校验失败");
    let mut probe = Command::new(&staged).arg("--setup-smoke").spawn()?;
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = probe.try_wait()? {
            ensure!(status.success(), "新程序启动检查失败");
            break;
        }
        if started.elapsed().as_secs() >= 60 {
            let _ = probe.kill();
            let _ = probe.wait();
            anyhow::bail!("新程序启动检查超时");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let backup = store.backup().map_err(anyhow::Error::msg)?;
    store
        .verify(backup["id"].as_str().context("备份编号无效")?)
        .map_err(anyhow::Error::msg)?;
    let result = replace(&exe, &staged, &old, || {
        ensure!(package.matches(&fs::read(&exe)?), "新程序校验失败");
        drop(guard);
        Command::new(&exe).spawn().context("无法启动新版")?;
        Ok(())
    });
    if result.is_err() && old.exists() {
        let path = temp.keep();
        anyhow::bail!("请从 {} 恢复 previous.exe", path.display());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_swap_works_while_the_executable_is_loaded() {
        // Only a disposable copy of this test runner, never the desktop app.
        let root = tempfile::tempdir().unwrap();
        let current = std::env::current_exe().unwrap();
        let name = "portable-swap-fixture.exe";
        if current.file_name().unwrap() == name {
            let dir = current.parent().unwrap();
            assert!(
                dir.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("sa-swap-")
            );
            let staged = dir.join("staged");
            let previous = dir.join("previous");
            assert_eq!(fs::read(&staged).unwrap(), b"fixture");
            replace(&current, &staged, &previous, || Ok(())).unwrap();
            return;
        }
        let test = tempfile::Builder::new()
            .prefix("sa-swap-")
            .tempdir_in(root.path())
            .unwrap();
        let copy = test.path().join(name);
        fs::copy(current, &copy).unwrap();
        fs::write(test.path().join("staged"), b"fixture").unwrap();
        let result = Command::new(&copy)
            .arg("portable_swap_works_while_the_executable_is_loaded")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        assert_eq!(fs::read(&copy).unwrap(), b"fixture");
    }
    #[test]
    fn portable_keeps_path_and_rolls_back_on_launch_error() {
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("Search Agent.exe");
        let previous = root.path().join("previous");
        let staged = root.path().join("next");
        fs::write(&exe, b"original").unwrap();
        fs::write(&staged, b"new").unwrap();
        assert_eq!(classify(&exe, None).unwrap(), Kind::Portable);
        assert_eq!(classify(&exe, Some(root.path())).unwrap(), Kind::Setup);
        assert!(replace(&exe, &staged, &previous, || anyhow::bail!("failed launch")).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"original");
        replace(&exe, &staged, &previous, || Ok(())).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new");
        assert_eq!(fs::read(&previous).unwrap(), b"original");
    }
}
