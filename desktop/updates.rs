//! Only an authenticated manifest for a newer stable tag can select a package.
//! Web content cannot supply a URL, path, hash or command argument.
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::signature::{ED25519, UnparsedPublicKey};
use semver::Version;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;

pub const CONFIRM: &str = "现在重启并安装已验证的新版？采集和筛选将停止，请先保存未提交的编辑。";
const LATEST: &str = "https://api.github.com/repos/kun111-web/search-agent/releases/latest";
const DOWNLOAD: &str = "https://github.com/kun111-web/search-agent/releases/download";
const CONTEXT: &[u8] = b"kun111-web/search-agent update v1\n";
const MARKER: &str = "<!-- search-agent-update-v1:";
const LIMIT: usize = 512 * 1024;
const PACKAGE_LIMIT: usize = 100 * 1024 * 1024;
const INVALID: &str = "无法识别正式版信息。";
const NETWORK: &str = "连接更新服务失败，请稍后重试。";
const UNTRUSTED: &str = "更新签名或文件校验失败，已停止更新。";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    #[serde(default)]
    body: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Setup,
    Portable,
    Mac,
}

impl Kind {
    fn filename(self, version: &str) -> String {
        let suffix = match self {
            Self::Setup => "Windows-x64-Setup.exe",
            Self::Portable => "Windows-x64-Portable.exe",
            Self::Mac => "macOS-Universal.dmg",
        };
        format!("Search-Agent-{version}-{suffix}")
    }
}

pub struct Package {
    version: String,
    kind: Kind,
    digest: String,
    bytes: Vec<u8>,
}

impl Package {
    pub fn version(&self) -> &str {
        &self.version
    }
    pub fn kind(&self) -> Kind {
        self.kind
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn matches(&self, data: &[u8]) -> bool {
        !data.is_empty() && format!("{:x}", Sha256::digest(data)) == self.digest
    }
}

fn compare(bytes: &[u8], current: &str) -> Result<(Release, bool), String> {
    let release: Release = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    let tag = release.tag_name.strip_prefix('v').ok_or(INVALID)?;
    let latest = Version::parse(tag).map_err(|_| INVALID)?;
    if release.draft || release.prerelease || !latest.pre.is_empty() || !latest.build.is_empty() {
        return Err(INVALID.into());
    }
    let installed = Version::parse(current).map_err(|_| INVALID)?;
    Ok((release, latest.cmp_precedence(&installed).is_gt()))
}

fn manifest_digest(body: &str, filename: &str, key: &[u8]) -> Result<String, String> {
    let (encoded, signature) = body
        .lines()
        .find_map(|line| {
            line.strip_prefix(MARKER)?
                .strip_suffix(" -->")?
                .split_once(':')
        })
        .ok_or(UNTRUSTED)?;
    let manifest = STANDARD.decode(encoded).map_err(|_| UNTRUSTED)?;
    let sig = STANDARD.decode(signature).map_err(|_| UNTRUSTED)?;
    let message = [CONTEXT, manifest.as_slice()].concat();
    UnparsedPublicKey::new(&ED25519, key)
        .verify(&message, &sig)
        .map_err(|_| UNTRUSTED)?;
    let mut digests = std::str::from_utf8(&manifest)
        .map_err(|_| UNTRUSTED)?
        .lines()
        .filter_map(|line| line.split_once("  "))
        .filter(|(_, file)| *file == filename);
    let (hash, _) = digests.next().ok_or(UNTRUSTED)?;
    if digests.next().is_some() || hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err(UNTRUSTED.into());
    }
    Ok(hash.to_owned())
}

fn trusted_host(url: &url::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port_or_known_default() == Some(443)
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
            )
        )
}

async fn get(endpoint: &str, metadata: bool) -> Result<Vec<u8>, String> {
    let client = reqwest::Client::builder()
        .https_only(!cfg!(test))
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if !metadata && attempt.previous().len() < 4 && trusted_host(attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .referer(false)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(if metadata { 15 } else { 120 }))
        .user_agent("Search-Agent")
        .build()
        .map_err(|_| NETWORK)?;
    let mut request = client.get(endpoint);
    if metadata {
        request = request.header(reqwest::header::ACCEPT, "application/vnd.github+json");
    }
    let mut response = request.send().await.map_err(|_| NETWORK)?;
    match response.status().as_u16() {
        200 => {}
        403 | 429 => return Err("更新请求受到限制，请稍后重试。".into()),
        _ => return Err("暂时无法获取更新，请稍后重试。".into()),
    }
    let limit = if metadata { LIMIT } else { PACKAGE_LIMIT };
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| NETWORK)? {
        if chunk.len() > limit - bytes.len() {
            return Err(INVALID.into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[derive(Clone, Default)]
pub struct Updater(Arc<Mutex<Option<Package>>>);

impl Updater {
    pub async fn check(&self, kind: Kind) -> Result<Value, String> {
        let mut pending = self.0.try_lock().map_err(|_| "正在检查更新，请稍候。")?;
        if let Some(p) = pending.as_ref() {
            return Ok(json!({"latest":p.version,"available":true}));
        }
        if cfg!(any(feature = "desktop-qa", feature = "macos-qa")) {
            // No real downloads, writes or installer launches in the desktop driver.
            return Ok(json!({"latest":"9.8.7","available":true}));
        }
        let (release, newer) = compare(&get(LATEST, true).await?, crate::VERSION)?;
        let version = &release.tag_name[1..];
        if newer {
            let name = kind.filename(version);
            let key = STANDARD
                .decode(include_str!("update-key.txt").trim())
                .map_err(|_| UNTRUSTED)?;
            let digest = manifest_digest(release.body.as_deref().unwrap_or_default(), &name, &key)?;
            let url = format!("{DOWNLOAD}/{}/{name}", release.tag_name);
            let bytes = get(&url, false).await?;
            let package = Package {
                kind,
                version: version.to_string(),
                digest,
                bytes,
            };
            if !package.matches(package.bytes()) {
                return Err(UNTRUSTED.into());
            }
            *pending = Some(package);
        }
        Ok(json!({"latest":version,"available":newer}))
    }

    pub fn take(&self) -> Result<Package, String> {
        self.0
            .try_lock()
            .map_err(|_| "更新尚未准备好。")?
            .take()
            .ok_or_else(|| "请重新检查更新。".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    fn release(tag: &str) -> Value {
        json!({"tag_name":tag,"draft":false,"prerelease":false,"html_url":"https://example.invalid/"})
    }

    #[test]
    fn compares_only_stable_tags() {
        let bytes = serde_json::to_vec(&release("v0.4.10")).unwrap();
        assert!(compare(&bytes, "0.4.9").unwrap().1);
        assert!(compare(&bytes, "0.4.10-rc.1").unwrap().1);
        for current in ["0.4.10", "0.5.0", "1.0.0"] {
            assert!(!compare(&bytes, current).unwrap().1);
        }
        for tag in [
            "0.4.1",
            "v0.4.1-rc.1",
            "v0.4.2+dev",
            "v1.2.3/other",
            "v<bad>",
        ] {
            assert!(compare(release(tag).to_string().as_bytes(), "0.4.0").is_err());
        }
        for key in ["draft", "prerelease"] {
            let mut data = release("v0.4.1");
            data[key] = json!(true);
            assert!(compare(data.to_string().as_bytes(), "0.4.0").is_err());
        }
    }

    #[test]
    fn only_signed_exact_version_and_platform_match() {
        let key = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap();
        let public = pair.public_key().as_ref();
        let bytes = b"local package".to_vec();
        let digest = format!("{:x}", Sha256::digest(&bytes));
        let file = Kind::Setup.filename("0.4.1");
        let manifest = format!("{digest}  {file}\n");
        let sig = pair.sign(&[CONTEXT, manifest.as_bytes()].concat());
        let body = format!(
            "Release\n{MARKER}{}:{} -->",
            STANDARD.encode(&manifest),
            STANDARD.encode(sig)
        );
        assert_eq!(manifest_digest(&body, &file, public).unwrap(), digest);
        for other in [
            Kind::Portable.filename("0.4.1"),
            Kind::Mac.filename("0.4.1"),
            Kind::Setup.filename("0.4.2"),
        ] {
            assert!(manifest_digest(&body, &other, public).is_err());
        }
        assert!(manifest_digest(&body, &file, &[0; 32]).is_err());
        assert!(
            manifest_digest(
                &body.replace(&STANDARD.encode(&manifest), &STANDARD.encode("edited")),
                &file,
                public
            )
            .is_err()
        );
        assert!(manifest_digest("", &file, public).is_err());
        let package = Package {
            version: "0.4.1".into(),
            kind: Kind::Setup,
            bytes,
            digest,
        };
        assert!(package.matches(package.bytes()));
        assert!(!package.matches(b"changed"));
        assert!(trusted_host(
            &url::Url::parse("https://release-assets.githubusercontent.com/asset").unwrap()
        ));
        for url in [
            "http://github.com",
            "https://github.com.example.invalid",
            "https://example.invalid@github.com",
            "https://github.com:444/",
        ] {
            assert!(!trusted_host(&url::Url::parse(url).unwrap()));
        }
    }
    #[tokio::test]
    async fn bounded_anonymous_get_handles_network_failures() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        for (status, body, expected) in [
            (200, release("v9.8.7").to_string(), true),
            (200, "{".into(), false),
            (
                200,
                " ".repeat(LIMIT) + &release("v9.8.7").to_string(),
                false,
            ),
            (302, String::new(), false),
            (429, String::new(), false),
            (500, String::new(), false),
        ] {
            let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}/latest", server.local_addr().unwrap());
            let task = tokio::spawn(async move {
                let (mut socket, _) = server.accept().await.unwrap();
                let mut req = Vec::new();
                while !req.ends_with(b"\r\n\r\n") {
                    req.push(socket.read_u8().await.unwrap());
                }
                let request = String::from_utf8(req).unwrap().to_lowercase();
                assert!(request.starts_with("get /latest http/1.1"));
                assert!(request.contains("user-agent: search-agent"));
                assert!(!request.contains("authorization:") && !request.contains("cookie:"));
                let response = format!(
                    "HTTP/1.1 {status} Test\r\nLocation: /elsewhere\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
            let result = get(&endpoint, true)
                .await
                .and_then(|bytes| compare(&bytes, crate::VERSION));
            task.await.unwrap();
            assert_eq!(result.is_ok(), expected);
            if expected {
                assert!(result.unwrap().1);
            }
        }
    }
}
