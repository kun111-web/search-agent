#![windows_subsystem = "windows"]
//! Invoked from the installer's private extraction directory. No registry-sourced
//! command line or legacy uninstaller is ever executed.
mod identity;
mod platform;
#[cfg(feature = "setup-qa")]
mod qa_window;
mod recovery;
mod registry;
#[cfg(not(feature = "setup-qa"))]
mod runtime;
mod transaction;

use anyhow::{Context, Result, bail, ensure};
use identity::*;
use platform::Paths;
use registry::Registry;
use semver::Version;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use webview2_com::Microsoft::Web::WebView2::Win32::GetAvailableCoreWebView2BrowserVersionString;
use windows::core::PCWSTR;

pub fn atomic(path: &Path, data: &[u8]) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("路径无效")?)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

fn has_runtime() -> bool {
    #[cfg(feature = "setup-qa")]
    if std::env::var("SEARCH_AGENT_SETUP_FAULT").as_deref() == Ok("runtime") {
        return false;
    }
    !search_agent::webview::wide(|p| unsafe {
        GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), p)
    })
    .is_empty()
}

#[cfg(not(feature = "setup-qa"))]
fn runtime_installer(source: &Path) -> Result<PathBuf> {
    let name = match option_env!("SEARCH_AGENT_RUNTIME_KIND") {
        Some("offline") => "MicrosoftEdgeWebView2RuntimeInstallerX64.exe",
        Some("online") => "MicrosoftEdgeWebview2Setup.exe",
        _ => bail!("安装助手缺少运行时信息，请从安装程序重新启动。"),
    };
    let path = source.join(name);
    ensure!(
        Some(hash(&path)?.as_str()) == option_env!("SEARCH_AGENT_WEBVIEW_SHA256"),
        "WebView2 安装组件校验失败，请重新下载安装包"
    );
    Ok(path)
}

fn ensure_runtime(_source: &Path) -> Result<()> {
    if has_runtime() {
        return Ok(());
    }
    #[cfg(not(feature = "setup-qa"))]
    return runtime::prepare(_source);
    #[cfg(feature = "setup-qa")]
    bail!(
        "无法使用 WebView2 Runtime。请联网重试，或从微软官网下载 Evergreen 独立安装程序并安装后再试。"
    )
}

/// Check the actual installation, repair and uninstall paths in the temporary
/// registry and profile. Do not return settings or credentials in the report.
#[cfg(not(feature = "setup-qa"))]
fn verify_empty_profile(store: &search_agent::storage::Store) -> Result<()> {
    let settings = store.settings().map_err(anyhow::Error::msg)?;
    for key in [
        "baseUrl",
        "model",
        "apiKey",
        "fallbackBaseUrl",
        "fallbackModel",
        "fallbackApiKey",
    ] {
        ensure!(settings[key] == "", "公开版包含非空 API 默认值");
    }
    ensure!(
        settings["defaultSites"] == serde_json::json!([])
            && settings["hasKey"] == false
            && settings["hasFallbackKey"] == false
            && !store.root().join("agent-settings.json").try_exists()?
            && !store.root().join("pool").try_exists()?
            && store
                .list_days()
                .map_err(anyhow::Error::msg)?
                .as_array()
                .is_some_and(Vec::is_empty),
        "公开版初始配置或数据不为空"
    );
    Ok(())
}

/// Self-test the exact packaged files and the real transaction, including
/// creation of the NSIS uninstaller. The caller cannot pass paths or registry
/// handles. A missing Runtime fails this diagnostic without installing it.
#[cfg(not(feature = "setup-qa"))]
fn verify_package(source: &Path) -> Result<String> {
    use search_agent::storage::Store;
    platform::init_com()?;
    check_path(source)?;
    ensure!(has_runtime(), "自检需要现有 WebView2 Runtime");
    runtime_installer(source)?;
    let root = tempfile::Builder::new()
        .prefix("check-")
        .tempdir_in(source)?;
    let paths = Paths::scoped(root.path())?;
    let registry = Registry::open(&paths)?;
    let dir = &paths.default;
    ensure!(registry.detect(&paths)?.is_none(), "自检注册表非空");
    let storage = Store::new(paths.data.clone(), paths.backups.clone());
    ensure!(
        !transaction::change(&paths, &registry, dir, None, Some(source))?,
        "自检安装不完整"
    );
    verify_empty_profile(&storage)?;
    let current = registry.detect(&paths)?.context("未找到自检安装记录")?;
    ensure!(
        same(&current.dir, dir) && current.version.to_string() == search_agent::VERSION,
        "自检安装版本异常"
    );
    for link in &paths.links {
        ensure!(platform::existing_link(link, dir)?, "自检快捷方式缺失");
    }
    let session = paths.data.join("browser-session.json");
    atomic(
        &session,
        br#"{"tabs":[],"collectorOpen":true,"activeIndex":0}"#,
    )?;
    let expected = hash(&session)?;
    ensure!(
        !transaction::change(&paths, &registry, dir, Some(&current), Some(source))?,
        "自检修复不完整"
    );
    let state = storage.status().map_err(anyhow::Error::msg)?;
    let id = state["backups"][0]["id"].as_str().context("自检备份缺失")?;
    storage.verify(id).map_err(anyhow::Error::msg)?;
    let repaired = registry.detect(&paths)?.context("未找到自检修复记录")?;
    verify_empty_profile(&storage)?;
    transaction::change(&paths, &registry, dir, Some(&repaired), None)?;
    ensure!(
        registry.detect(&paths)?.is_none() && !dir.try_exists()? && hash(&session)? == expected,
        "自检未正确卸载或保留数据"
    );
    for link in &paths.links {
        ensure!(!link.try_exists()?, "自检入口未移除");
    }
    verify_empty_profile(&storage)?;
    drop(registry);
    root.close()?;
    Ok("Verified=1".into())
}

fn run(source: &Path) -> Result<String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or_default();
    #[cfg(not(feature = "setup-qa"))]
    if cmd == "verify-package" && args.len() == 1 {
        return verify_package(source);
    }
    #[cfg(not(feature = "setup-qa"))]
    ensure!(
        std::env::var_os("SEARCH_AGENT_SETUP_CASE").is_none(),
        "隔离测试不能使用交付版安装助手"
    );
    #[cfg(feature = "setup-qa")]
    if cmd == "qa-window" {
        let paths = Paths::new()?;
        check_path(source)?;
        ensure!(
            paths.scope.as_ref().is_some_and(|root| under(source, root)),
            "模拟窗口超出隔离范围"
        );
        qa_window::window_fixture(source);
        std::process::exit(0);
    }
    ensure!(
        matches!(
            (cmd, args.len()),
            ("probe", 1) | ("install" | "uninstall", 2)
        ),
        "请通过安装程序运行"
    );
    platform::init_com()?;
    let paths = Paths::new()?;
    #[cfg(feature = "setup-qa")]
    ensure!(
        paths.scope.as_ref().is_some_and(|root| under(source, root)),
        "安装助手必须位于隔离目录"
    );
    let lock = paths.state.join("setup.lock");
    check_path(&lock)?;
    let guard = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock)?;
    guard
        .try_lock()
        .context("另一安装任务仍在运行，请稍后重试")?;
    let registry = Registry::open(&paths)?;
    transaction::recover(&paths, &registry)?;
    let installed = registry.detect(&paths)?;
    let dir = installed
        .as_ref()
        .map(|old| &old.dir)
        .unwrap_or(&paths.default);
    if cmd == "uninstall" {
        let old = installed.context("找不到有效的已安装版本，未删除任何文件")?;
        ensure!(
            same(Path::new(&args[1]), &old.dir) && old.version.to_string() == search_agent::VERSION,
            "卸载器与安装目录或版本不匹配，已停止"
        );
        transaction::change(&paths, &registry, &old.dir, Some(&old), None)?;
        return Ok("Message=卸载完成。数据库、历史记录和个人设置已保留。".into());
    }
    let version = Version::parse(search_agent::VERSION)?;
    let mut mode = "fresh";
    let mut previous = String::new();
    if let Some(old) = &installed {
        ensure!(
            old.version <= version,
            "已安装更高版本 {}，为保护现有数据已阻止降级。",
            old.version
        );
        mode = if old.version == version {
            "repair"
        } else {
            "upgrade"
        };
        previous = old.version.to_string();
    }
    if cmd == "probe" {
        let running = installed.is_some() && platform::running(&dir.join(APP))?;
        return Ok(format!(
            "Mode={mode}\r\nDirectory={}\r\nPrevious={previous}\r\nRunning={}\r\nRuntime={}",
            dir.display(),
            u8::from(running),
            u8::from(has_runtime())
        ));
    }
    let chosen = PathBuf::from(&args[1]);
    ensure!(
        installed.is_none() || same(dir, &chosen),
        "升级时请使用已有安装目录"
    );
    paths.check_install(&chosen)?;
    ensure_runtime(source)?;
    let partial =
        transaction::change(&paths, &registry, &chosen, installed.as_ref(), Some(source))?;
    Ok(format!("Partial={}", u8::from(partial)))
}

fn main() {
    let Ok(exe) = std::env::current_exe() else {
        std::process::exit(2)
    };
    let Some(source) = exe.parent() else {
        std::process::exit(2)
    };
    let result = run(source);
    let code = if result.is_ok() { 0 } else { 1 };
    let message = result
        .unwrap_or_else(|e| format!("Message={}", format!("{e:#}").replace(['\r', '\n'], " ")));
    let data: Vec<u8> = format!("\u{feff}[Setup]\r\n{message}\r\n")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    if atomic(&source.join("result.ini"), &data).is_err() {
        std::process::exit(2);
    }
    std::process::exit(code);
}
