use crate::{
    atomic,
    identity::*,
    platform::{self, Paths},
    recovery::{Incoming, MigrationUndo},
    registry::{Existing, Registry, Snapshot},
};
use anyhow::{Context, Result, bail, ensure};
use search_agent::storage::Store;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const STAGE: &str = ".search-agent-transaction";
const JOURNAL: &str = "pending.json";

#[derive(Serialize, Deserialize)]
struct Journal {
    target: PathBuf,
    previous: Snapshot,
    old: Files,
    links: [bool; 2],
    desired: Snapshot,
    #[serde(default)]
    incoming: BTreeMap<String, Incoming>,
    #[serde(default)]
    migration: Option<MigrationUndo>,
    committed: bool,
}

fn fault(_at: &str) -> Result<()> {
    #[cfg(feature = "setup-qa")]
    if let Ok(injection) = std::env::var("SEARCH_AGENT_SETUP_FAULT") {
        if injection == format!("interrupt-{_at}") {
            std::process::exit(97);
        }
        ensure!(injection != _at, "隔离测试故障 {_at}");
    }
    Ok(())
}

fn allowed_new(dir: &Path) -> Result<()> {
    if dir.try_exists()? {
        ensure!(
            fs::read_dir(dir)?.next().is_none(),
            "目标目录不是空目录。请使用独立的空目录，以免影响其他文件。"
        );
    }
    Ok(())
}

fn precheck(dir: &Path, old: Option<&Existing>) -> Result<()> {
    ensure!(
        !dir.join(STAGE).try_exists()?,
        "安装目录内已有未确认的恢复文件，请保留原件并检查安装状态"
    );
    if let Some(old) = old {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let name = path
                .file_name()
                .context("文件名无法识别")?
                .to_string_lossy()
                .to_lowercase();
            check_path(&path)?;
            if old
                .files
                .keys()
                .any(|known| known.eq_ignore_ascii_case(&name))
            {
                continue;
            }
            ensure!(
                ![
                    ".dll",
                    ".exe",
                    ".local",
                    ".manifest",
                    ".cmd",
                    ".com",
                    ".bat"
                ]
                .iter()
                .any(|suffix| name.ends_with(suffix)),
                "安装目录内有来源不明的可执行文件，请先核对该目录"
            );
        }
    } else {
        allowed_new(dir)?;
    }
    Ok(())
}

fn smoke(dir: &Path, temp: &Path) -> Result<std::process::ExitStatus> {
    let mut child = Command::new(dir.join(APP))
        .arg("--setup-smoke")
        .current_dir(dir)
        .env("TMP", temp)
        .env("TEMP", temp)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x08000000)
        .spawn()
        .context("无法启动新版程序")?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if start.elapsed() > Duration::from_secs(60) {
            // Only the isolated child spawned above. Never terminate a user's running app.
            let _ = child.kill();
            let _ = child.wait();
            bail!("新版启动检查超时");
        }
        thread::sleep(Duration::from_millis(150));
    }
}

fn check_start(dir: &Path, paths: &Paths, _source: &Path) -> Result<()> {
    // Use a fresh writable local directory. Redirected/system TEMP folders
    // may not permit a WebView2 user-data directory or its renderer sandbox.
    let tmp = tempfile::Builder::new()
        .prefix("ui-")
        .tempdir_in(&paths.state)
        .context("无法创建启动检查目录，请确认本地应用数据目录可写")?;
    let status = smoke(dir, tmp.path())?;
    if status.success() {
        return Ok(());
    }
    let runtime = status.code() == Some(search_agent::RUNTIME_FAILURE as i32);
    #[cfg(not(feature = "setup-qa"))]
    if runtime && paths.scope.is_none() {
        // This branch is unreachable from /VERIFY or any isolated setup.
        crate::runtime::retry_after_failure(_source)?;
        let second = smoke(dir, tmp.path())?;
        ensure!(
            second.success(),
            "WebView2 修复后仍然无法启动（代码 {}）。请检查应用数据目录写入权限和系统策略。",
            second
        );
        return Ok(());
    }
    if runtime {
        bail!(
            "WebView2 初始化失败，请检查微软运行时和应用数据目录权限（代码 {}）。",
            status
        );
    }
    bail!(
        "程序启动检查未通过（{}）。请核对程序文件、应用数据目录和系统权限。",
        status
    )
}

impl Journal {
    fn save(&self, paths: &Paths) -> Result<()> {
        atomic(&paths.state.join(JOURNAL), &serde_json::to_vec(self)?)
    }
    fn validate(&self, paths: &Paths) -> Result<Files> {
        paths.check_install(&self.target)?;
        let stage = self.target.join(STAGE);
        check_path(&stage)?;
        ensure!(
            !self.previous.is_empty() || !self.desired.is_empty(),
            "安装恢复记录缺少原版本和目标版本"
        );
        if self.previous.is_empty() {
            ensure!(self.old.is_empty(), "恢复记录中的旧版文件无效");
        } else {
            let (dir, _) = self.previous.identity()?;
            ensure!(same(&dir, &self.target), "原版本恢复目录不一致");
            ensure!(
                self.old == self.previous.files()?,
                "原程序文件校验信息不一致"
            );
        }
        if self.desired.is_empty() {
            return Ok(Files::new());
        }
        ensure!(
            same(&self.desired.identity()?.0, &self.target),
            "恢复目录与安装目录不符"
        );
        self.desired.files()
    }
    fn finish(&self, paths: &Paths, registry: &Registry) -> Result<()> {
        let new = self.validate(paths)?;
        let stage = self.target.join(STAGE);
        let saved = stage.join("old");
        let incoming = stage.join("new");
        if self.committed {
            verify_files(&self.target, &new)?;
            for (name, digest) in &self.old {
                remove_verified(&saved.join(name), digest)?;
            }
        } else {
            for (name, digest) in &new {
                let path = self.target.join(name);
                let previous = saved.join(name);
                check_path(&path)?;
                check_path(&previous)?;
                if !self.old.contains_key(name) || previous.try_exists()? {
                    remove_verified(&path, digest)?;
                }
            }
            for (name, digest) in &self.old {
                let backup = saved.join(name);
                let target = self.target.join(name);
                check_path(&backup)?;
                check_path(&target)?;
                if backup.try_exists()? {
                    ensure!(
                        !target.try_exists()? && hash(&backup)? == *digest,
                        "旧程序文件已变化，请保留恢复现场并核对备份"
                    );
                    fs::rename(backup, target)?;
                }
            }
            verify_files(&self.target, &self.old)?;
            if let Some(undo) = &self.migration {
                undo.restore(paths, &self.desired.identity()?.1.to_string())?;
            }
            registry.apply(&self.previous)?;
            for (link, was_present) in paths.links.iter().zip(self.links) {
                platform::set_link(link, &self.target, was_present)?;
            }
        }
        for (name, digest) in &new {
            let temp = incoming.join(name);
            check_path(&temp)?;
            if !temp.try_exists()? {
                continue;
            }
            let actual = hash(&temp)?;
            if &actual == digest {
                fs::remove_file(&temp)?;
            } else {
                let owner = self
                    .incoming
                    .get(name)
                    .context("暂存文件没有归属记录，已保留现场")?;
                owner.quarantine(paths, &temp, &actual)?;
            }
        }
        // No recursive delete: only verified files and empty known directories.
        for child in ["locales", "resources"] {
            let _ = fs::remove_dir(saved.join(child));
            if self.committed
                && self
                    .old
                    .keys()
                    .any(|name| name.starts_with(&format!("{child}\\")))
            {
                let _ = fs::remove_dir(self.target.join(child));
            }
        }
        for dir in [&incoming, &saved, &stage] {
            check_path(dir)?;
            if dir.try_exists()? {
                fs::remove_dir(dir).context("恢复目录内存在未确认文件，请检查后重试")?;
            }
        }
        fs::remove_file(paths.state.join(JOURNAL))?;
        if self.committed && new.is_empty() {
            let _ = fs::remove_dir(&self.target);
        }
        Ok(())
    }
}

fn remove_verified(path: &Path, digest: &str) -> Result<()> {
    check_path(path)?;
    if path.try_exists()? {
        ensure!(
            hash(path)? == digest,
            "程序文件发生变化，已保留现场。请检查安装目录和恢复文件。"
        );
        fs::remove_file(path)?;
    }
    Ok(())
}

pub fn recover(paths: &Paths, registry: &Registry) -> Result<()> {
    let file = paths.state.join(JOURNAL);
    check_path(&file)?;
    if file.try_exists()? {
        let journal: Journal = serde_json::from_slice(&fs::read(&file)?)
            .context("安装恢复记录受损，请保留备份和恢复目录")?;
        let _desktop_lock = lock_desktop(paths)?;
        journal
            .finish(paths, registry)
            .context("上次安装未完成，请先退出程序并重试")?;
    }
    Ok(())
}

fn lock_desktop(paths: &Paths) -> Result<Option<fs::File>> {
    if !paths.data.try_exists()? {
        return Ok(None);
    }
    let path = paths.data.join("desktop.lock");
    check_path(&path)?;
    let guard = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    guard
        .try_lock()
        .context("应用数据正在使用，请退出其他实例后重试")?;
    Ok(Some(guard))
}

pub fn change(
    paths: &Paths,
    registry: &Registry,
    target: &Path,
    previous: Option<&Existing>,
    source: Option<&Path>,
) -> Result<bool> {
    paths.check_install(target)?;
    precheck(target, previous)?;
    let links = [
        platform::existing_link(&paths.links[0], target)?,
        platform::existing_link(&paths.links[1], target)?,
    ];
    let storage = Store::new(paths.data.clone(), paths.backups.clone());
    let mut partial = false;
    let mut needs_backup = previous.is_some();
    let mut desired = Snapshot::default();
    if let Some(source) = source {
        let app = hash(&source.join(APP))?;
        ensure!(
            Some(app.as_str()) == option_env!("SEARCH_AGENT_PAYLOAD_SHA256"),
            "安装程序载荷校验失败，请重新下载安装包"
        );
        let files = rust_files(&app, &hash(&source.join(UNINSTALL))?)?;
        for name in files.keys() {
            verify_pe(&source.join(name), search_agent::VERSION)?;
        }
        let bytes =
            fs::metadata(source.join(APP))?.len() + fs::metadata(source.join(UNINSTALL))?.len();
        platform::check_space(target, bytes)?;
        desired = Snapshot::for_install(target, &files, bytes);
        let preflight = storage
            .preflight()
            .map_err(anyhow::Error::msg)
            .context("原数据预检失败")?;
        needs_backup |= preflight["legacy"] == true;
    }
    if previous.is_some() {
        platform::close_app(target)?;
    }
    // Use the same lock as the real Rust desktop. The smoke process uses
    // an independent profile so it will not write a session into these data.
    let _desktop_lock = lock_desktop(paths)?;
    let mut backup_id = String::new();
    if source.is_some() && needs_backup {
        fault("backup")?;
        let backup = storage
            .backup()
            .map_err(anyhow::Error::msg)
            .context("备份失败，未更改程序")?;
        let id = backup["id"].as_str().context("无法识别备份编号")?;
        backup_id = id.into();
        storage
            .verify(id)
            .map_err(anyhow::Error::msg)
            .context("原数据备份校验失败")?;
        partial = backup["warnings"]
            .as_array()
            .is_some_and(|list| !list.is_empty());
    }
    ensure!(
        !platform::running(&target.join(APP))?,
        "程序重新打开，请退出后重试"
    );
    paths.check_install(target)?;
    precheck(target, previous)?;
    let mut j = Journal {
        target: target.into(),
        previous: previous.map(|old| old.snapshot.clone()).unwrap_or_default(),
        old: previous.map(|old| old.files.clone()).unwrap_or_default(),
        links,
        desired,
        incoming: BTreeMap::new(),
        migration: None,
        committed: false,
    };
    let new = j.validate(paths)?;
    verify_files(target, &j.old)?;
    fs::create_dir_all(target)?;
    j.save(paths)?;
    let result = (|| -> Result<()> {
        let stage = target.join(STAGE);
        fs::create_dir(&stage)?;
        let saved = stage.join("old");
        let incoming = stage.join("new");
        fs::create_dir(&saved)?;
        fs::create_dir(&incoming)?;
        if let Some(source) = source {
            for name in new.keys() {
                let mut src = fs::File::open(source.join(name))?;
                let mut dst = fs::File::create_new(incoming.join(name))?;
                let owner = Incoming::identify(&dst, src.metadata()?.len())?;
                j.incoming.insert(name.clone(), owner);
                j.save(paths)?;
                std::io::copy(&mut src, &mut dst)?;
                dst.sync_all()?;
            }
            verify_files(&incoming, &new)?;
        }
        fault("staged")?;
        for name in j.old.keys() {
            let backup = saved.join(name);
            fs::create_dir_all(backup.parent().context("恢复目录无效")?)?;
            fs::rename(target.join(name), backup)
                .context("无法移动旧程序文件，请检查占用和权限")?;
        }
        fault("removed")?;
        for name in new.keys() {
            ensure!(
                !target.join(name).try_exists()?,
                "目录中出现同名文件，已停止更新"
            );
            fs::rename(incoming.join(name), target.join(name))?;
        }
        verify_files(target, &new)?;
        if let Some(input) = source {
            fault("smoke")?;
            check_start(target, paths, input)?;
        }
        fault("installed")?;
        registry.apply(&j.desired)?;
        fault("registered")?;
        for link in &paths.links {
            platform::set_link(link, target, source.is_some())?;
        }
        fault("shortcuts")?;
        // The verified backup has already compared the original files, records
        // and settings. Publish migration status only after the new app starts.
        if source.is_some() {
            fault("migration")?;
            j.migration = Some(MigrationUndo::capture(paths, &backup_id)?);
            j.save(paths)?;
            let result = storage
                .migrate()
                .map_err(anyhow::Error::msg)
                .context("迁移检查失败，保留旧程序")?;
            partial |= result["status"] == "partial";
            fault("state-written")?;
        }
        j.committed = true;
        j.save(paths).context("无法确认安装完成")?;
        Ok(())
    })();
    if let Err(error) = result {
        j.committed = false;
        j.finish(paths, registry)
            .with_context(|| format!("{error:#}。自动恢复未完成，请退出程序并重新运行安装包"))?;
        bail!("{error:#}。程序变更已回滚，原数据保留。");
    }
    fault("committed")?;
    j.finish(paths, registry)
        .context("程序切换已完成，清理暂未结束。请退出程序后再次运行安装包。")?;
    Ok(partial)
}
