//! Online preparation only. Never launched by /VERIFY, uninstall or the QA installer.
use crate::{has_runtime, identity::hash, runtime_installer};
use anyhow::{Context, Result, bail, ensure};
use std::{fs::File, io::Write, path::Path, process::Command, time::Duration};

// Official Evergreen x64 destination of LinkId=2124701 at build time.
// SHA-256 pinned after verifying Microsoft Corporation's Authenticode signature.
// The bootstrapper remains the primary, automatically up-to-date installation.
const URL: &str = "https://msedge.sf.dl.delivery.mp.microsoft.com/filestreamingservice/files/dce095bb-66f3-4fd6-b0f0-fe4592ee7bc4/MicrosoftEdgeWebView2RuntimeInstallerX64.exe";
const BYTES: u64 = 295_200_992;
const DIGEST: &str = "3676000d661ef2532b384d985c4e508862f3f7c0426a9e7c66895c28d9f0c8ac";

fn ready(mut detected: impl FnMut() -> bool, mut pause: impl FnMut()) -> bool {
    for _ in 0..20 {
        if detected() {
            return true;
        }
        pause();
    }
    detected()
}

fn run(exe: &Path) -> Result<bool> {
    let status = Command::new(exe)
        .args(["/silent", "/install"])
        .status()
        .context("无法启动微软 WebView2 安装程序")?;
    // Another install might finish while the bootstrapper is still running.
    let available = ready(has_runtime, || {
        std::thread::sleep(Duration::from_millis(500))
    });
    Ok(available && status.success())
}

async fn download(path: &Path) -> Result<()> {
    let mut response = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(480))
        .build()?
        .get(URL)
        .send()
        .await?
        .error_for_status()?;
    ensure!(
        response.content_length().is_none_or(|len| len == BYTES),
        "微软运行时下载大小不符"
    );
    let mut dest = File::create_new(path)?;
    let mut len = 0;
    while let Some(chunk) = response.chunk().await? {
        len += chunk.len() as u64;
        ensure!(len <= BYTES, "微软运行时下载超出大小限制");
        dest.write_all(&chunk)?;
    }
    dest.sync_all()?;
    drop(dest);
    ensure!(
        len == BYTES && hash(path)? == DIGEST,
        "微软运行时下载未通过完整性校验"
    );
    Ok(())
}

fn standalone(source: &Path) -> Result<()> {
    let dir = tempfile::Builder::new()
        .prefix("runtime-")
        .tempdir_in(source)?;
    let path = dir
        .path()
        .join("MicrosoftEdgeWebView2RuntimeInstallerX64.exe");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(download(&path))
        .map_err(|_| {
            anyhow::anyhow!(
                "未能从微软下载并校验 WebView2。请检查网络或代理，然后重新运行安装程序。"
            )
        })?;
    if !run(&path)? && !has_runtime() {
        bail!("WebView2 安装后仍不可用。请检查 Windows 安装权限和设备管理策略，然后重试。");
    }
    Ok(())
}

pub fn prepare(source: &Path) -> Result<()> {
    let installer = runtime_installer(source)?;
    if run(&installer).unwrap_or_default() || has_runtime() {
        return Ok(());
    }
    standalone(source)
}

pub fn retry_after_failure(source: &Path) -> Result<()> {
    // Detection succeeded but an actual clean controller failed. Try the
    // official maintenance path once before repeating the full smoke check.
    let installer = runtime_installer(source)?;
    if !run(&installer).unwrap_or_default() {
        standalone(source)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn late_registration_and_absent_runtime_are_distinct() {
        let mut count = 0;
        assert!(ready(
            || {
                count += 1;
                count == 4
            },
            || {}
        ));
        assert_eq!(count, 4);
        assert!(!ready(|| false, || {}));
    }
    #[test]
    #[ignore = "Explicit Microsoft download, checks digest only and never executes the installer"]
    fn microsoft_fallback_matches_pinned_release() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("runtime.download");
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(download(&path))?;
        assert_eq!(hash(&path)?, DIGEST);
        Ok(())
    }
}
