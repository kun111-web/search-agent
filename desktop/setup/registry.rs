use crate::{identity::*, platform::Paths};
use anyhow::{Context, Result, bail, ensure};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};
use winreg::{RegKey, enums::*};

const PRODUCT: &str = r"Software\512246b6-27f9-4a77-ab66-748d66b28e6e";
const REMOVE: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\512246b6-27f9-4a77-ab66-748d66b28e6e";
const APP_ID: &str = "com.searchagent.desktop.rust";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
enum Value {
    Text(String),
    Number(u32),
}
type Values = BTreeMap<String, Value>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Snapshot {
    product: Option<Values>,
    remove: Option<Values>,
}

pub struct Existing {
    pub dir: PathBuf,
    pub version: Version,
    pub files: Files,
    pub snapshot: Snapshot,
}

pub struct Registry {
    user: RegKey,
    machine: RegKey,
}

fn values(root: &RegKey, path: &str, view: u32) -> Result<Option<Values>> {
    let key = match root.open_subkey_with_flags(path, KEY_READ | view) {
        Ok(k) => k,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("无法读取已有安装记录"),
    };
    ensure!(
        key.enum_keys().next().is_none(),
        "安装记录包含未知子键，请检查安装状态"
    );
    let mut fields = Values::new();
    for pair in key.enum_values() {
        let (name, value) = pair?;
        let v = match value.vtype {
            REG_SZ => Value::Text(key.get_value(&name)?),
            REG_DWORD => Value::Number(key.get_value(&name)?),
            _ => bail!("安装记录包含未知类型，已停止升级"),
        };
        fields.insert(name, v);
    }
    Ok(Some(fields))
}

fn field<'a>(v: &'a Values, key: &str) -> Result<&'a str> {
    match v.get(key) {
        Some(Value::Text(s)) => Ok(s),
        _ => bail!("安装记录缺少 {key}，请检查旧版程序"),
    }
}

impl Snapshot {
    fn read(root: &RegKey, view: u32) -> Result<Self> {
        Ok(Self {
            product: values(root, PRODUCT, view)?,
            remove: values(root, REMOVE, view)?,
        })
    }
    pub fn is_empty(&self) -> bool {
        self.product.is_none() && self.remove.is_none()
    }
    pub fn for_install(dir: &Path, files: &Files, bytes: u64) -> Self {
        let ver = search_agent::VERSION;
        let uninstall = format!("\"{}\"", dir.join(UNINSTALL).display());
        let product = Values::from([
            (
                "InstallLocation".into(),
                Value::Text(dir.display().to_string()),
            ),
            ("AppId".into(), Value::Text(APP_ID.into())),
            ("ProgramSha256".into(), Value::Text(files[APP].clone())),
            (
                "UninstallSha256".into(),
                Value::Text(files[UNINSTALL].clone()),
            ),
        ]);
        let remove = Values::from([
            (
                "DisplayName".into(),
                Value::Text(format!("{} {ver}", search_agent::PROFILE_NAME)),
            ),
            ("DisplayVersion".into(), Value::Text(ver.into())),
            (
                "InstallLocation".into(),
                Value::Text(dir.display().to_string()),
            ),
            (
                "DisplayIcon".into(),
                Value::Text(format!("{},0", dir.join(APP).display())),
            ),
            (
                "QuietUninstallString".into(),
                Value::Text(format!("{uninstall} /S")),
            ),
            ("UninstallString".into(), Value::Text(uninstall)),
            (
                "EstimatedSize".into(),
                Value::Number(bytes.div_ceil(1024) as u32),
            ),
            ("NoModify".into(), Value::Number(1)),
            ("NoRepair".into(), Value::Number(1)),
        ]);
        Self {
            product: Some(product),
            remove: Some(remove),
        }
    }
    pub fn identity(&self) -> Result<(PathBuf, Version)> {
        let remove = self
            .remove
            .as_ref()
            .context("遗留安装记录不完整，缺少卸载项")?;
        let v = Version::parse(field(remove, "DisplayVersion")?).context("无法识别已安装的版本")?;
        let product = self
            .product
            .as_ref()
            .context("缺少产品注册项，请检查原安装记录")?;
        ensure!(v.to_string() != LEGACY, "独立安装版不能接管旧版安装记录");
        let args = "";
        let dir = parse_uninstall(field(remove, "UninstallString")?, args)?;
        let quiet = parse_uninstall(
            field(remove, "QuietUninstallString")?,
            &format!("{args} /S"),
        )?;
        ensure!(
            same(&quiet, &dir)
                && field(remove, "DisplayName")? == format!("{} {v}", search_agent::PROFILE_NAME)
                && field(remove, "DisplayIcon")?
                    .eq_ignore_ascii_case(&format!("{},0", dir.join(APP).display())),
            "产品名称、图标或卸载命令不一致"
        );
        for records in [product, remove] {
            if records.contains_key("InstallLocation") {
                ensure!(
                    same(&dir, Path::new(field(records, "InstallLocation")?)),
                    "安装和卸载目录不一致"
                );
            }
        }
        ensure!(
            field(product, "AppId")? == APP_ID,
            "产品标识不匹配，已停止安装"
        );
        Ok((dir, v))
    }
    pub fn files(&self) -> Result<Files> {
        let product = self.product.as_ref().context("无法核对新版本文件清单")?;
        rust_files(
            field(product, "ProgramSha256")?,
            field(product, "UninstallSha256")?,
        )
    }
}

impl Registry {
    pub fn open(paths: &Paths) -> Result<Self> {
        if paths.scope.is_none() {
            #[cfg(feature = "setup-qa")]
            bail!("隔离安装不能使用系统注册表");
            #[cfg(not(feature = "setup-qa"))]
            return Ok(Self {
                user: RegKey::predef(HKEY_CURRENT_USER),
                machine: RegKey::predef(HKEY_LOCAL_MACHINE),
            });
        }
        let open = |name: &str| -> Result<RegKey> {
            let path = paths.state.join(name);
            check_path(&path)?;
            Ok(RegKey::load_app_key(path, true)?)
        };
        Ok(Self {
            user: open("user.dat")?,
            machine: open("machine.dat")?,
        })
    }

    pub fn detect(&self, paths: &Paths) -> Result<Option<Existing>> {
        let mut found = None;
        for (root, system) in [(&self.machine, true), (&self.user, false)] {
            for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
                let record = Snapshot::read(root, view)?;
                if record.is_empty() {
                    continue;
                }
                ensure!(
                    !system,
                    "检测到系统级安装。为保护其他账户，请让管理员处理该版本后再运行本安装包。"
                );
                if let Some(ref previous) = found {
                    ensure!(
                        previous == &record,
                        "发现多个不一致的安装记录，请先核对旧版目录"
                    );
                } else {
                    found = Some(record);
                }
            }
        }
        let Some(snapshot) = found else {
            return Ok(None);
        };
        let (dir, version) = snapshot.identity()?;
        paths.check_install(&dir)?;
        let files = snapshot.files()?;
        verify_files(&dir, &files)?;
        for name in files.keys() {
            verify_pe(&dir.join(name), &version.to_string())?;
        }
        Ok(Some(Existing {
            dir,
            version,
            files,
            snapshot,
        }))
    }

    pub fn apply(&self, desired: &Snapshot) -> Result<()> {
        for (path, entries) in [(PRODUCT, &desired.product), (REMOVE, &desired.remove)] {
            let before = values(&self.user, path, KEY_WOW64_64KEY)?;
            if entries == &before {
                continue;
            }
            if let Some(fields) = entries {
                let (key, _) = self
                    .user
                    .create_subkey_with_flags(path, KEY_WRITE | KEY_WOW64_64KEY)?;
                for (name, value) in fields {
                    match value {
                        Value::Text(s) => key.set_value(name, s)?,
                        Value::Number(n) => key.set_value(name, n)?,
                    }
                }
                for name in before.iter().flat_map(|map| map.keys()) {
                    if !fields.contains_key(name) {
                        key.delete_value(name)?;
                    }
                }
            } else if before.is_some() {
                self.user.delete_subkey_with_flags(path, KEY_WOW64_64KEY)?;
            }
        }
        ensure!(
            Snapshot::read(&self.user, KEY_WOW64_64KEY)? == *desired,
            "安装记录校验失败"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_registry_keeps_other_installations_untouched() -> Result<()> {
        const OLD: [&str; 2] = [
            r"Software\8ebf2603-4df6-548c-811b-57ee8f332d23",
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\8ebf2603-4df6-548c-811b-57ee8f332d23",
        ];
        let temp = tempfile::tempdir()?;
        let paths = Paths::scoped(temp.path())?;
        let registry = Registry::open(&paths)?;
        for hive in [&registry.user, &registry.machine] {
            for key in OLD {
                hive.create_subkey(key)?
                    .0
                    .set_value("sentinel", &"original")?;
            }
        }
        assert!(registry.detect(&paths)?.is_none());
        let files = rust_files(&"a".repeat(64), &"b".repeat(64))?;
        let mut snapshot = Snapshot::for_install(&paths.default, &files, 2000);
        registry.apply(&snapshot)?;
        assert_eq!(snapshot.identity()?.0, paths.default);
        assert_eq!(
            field(snapshot.product.as_ref().unwrap(), "AppId")?,
            "com.searchagent.desktop.rust"
        );
        assert_eq!(
            field(snapshot.remove.as_ref().unwrap(), "DisplayName")?,
            format!("Search Agent Rust {}", search_agent::VERSION)
        );
        snapshot.product.as_mut().unwrap().insert(
            "AppId".into(),
            Value::Text("com.searchagent.desktop".into()),
        );
        assert!(snapshot.identity().is_err());
        snapshot
            .remove
            .as_mut()
            .unwrap()
            .insert("DisplayVersion".into(), Value::Text(LEGACY.into()));
        assert!(
            snapshot
                .identity()
                .unwrap_err()
                .to_string()
                .contains("独立安装版")
        );
        registry.apply(&Snapshot::default())?;
        assert!(registry.detect(&paths)?.is_none());
        for hive in [&registry.user, &registry.machine] {
            for key in OLD {
                let value: String = hive.open_subkey(key)?.get_value("sentinel")?;
                assert_eq!(value, "original");
            }
        }
        Ok(())
    }
}
