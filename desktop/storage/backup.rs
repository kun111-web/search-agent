//! 备份只包含业务文件。manifest 清单本身的 SHA-256 作为目录 ID，恢复前还要
//! 重新遍历并校验每个文件；从不直接拿外部清单里的相对路径拼接到用户目录。
use super::{Result, Store, archive, files, settings};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};
const SCHEMA: u32 = 1;
const CONFIG_FILES: [&str; 4] = [
    "agent-settings.json",
    "browser-session.json",
    "orb-panel.json",
    "filter-cache.json",
];

#[derive(Serialize, Deserialize, PartialEq, Eq, Debug)]
struct Entry {
    bytes: u64,
    sha256: String,
}
type Index = BTreeMap<String, Entry>;

#[derive(Default, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
struct Stats {
    archive_count: usize,
    pool_count: usize,
    skipped: usize,
    #[serde(default)]
    repaired_utf16: usize,
    days: usize,
    json_days: usize,
    jsonl_days: usize,
    migrated_files: usize,
    shadowed_json: usize,
    warnings: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    schema: u32,
    version: String,
    created_at: String,
    entries: Index,
    stats: Stats,
}

fn sizes(index: &Index) -> u64 {
    index.values().fold(0, |sum, f| sum.saturating_add(f.bytes))
}

fn transfer(path: &Path, mut dest: impl Write) -> Result<Entry> {
    #[cfg(target_os = "macos")]
    if path
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.starts_with("agent-settings.json"))
    {
        let bytes = zeroize::Zeroizing::new(files::get(path)?.ok_or("未找到设置文件")?);
        settings::check_copy(&bytes)?;
        dest.write_all(&bytes).map_err(files::error)?;
        return Ok(Entry {
            bytes: bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&*bytes)),
        });
    }
    let mut source = files::read(path)?;
    let mut sha = Sha256::new();
    let mut bytes = 0;
    let mut buf = vec![0; 128 * 1024];
    loop {
        let n = source.read(&mut buf).map_err(files::error)?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
        dest.write_all(&buf[..n]).map_err(files::error)?;
        bytes += n as u64;
    }
    Ok(Entry {
        bytes,
        sha256: format!("{:x}", sha.finalize()),
    })
}

// 同一规则同时约束新快照、旧清单和恢复过程。附加文档、旧临时文件和任意
// 子目录均留在原处，不能因为它们出现在旧版清单中就恢复、删除或覆盖。
pub(super) fn managed(key: &str) -> bool {
    if let Some((area, name)) = key.split_once('/') {
        let Some((date, suffix)) = name.split_once('.') else {
            return false;
        };
        return archive::date_ok(date)
            && matches!(
                (area, suffix),
                ("archive", "json" | "jsonl" | "json.migrated") | ("pool", "jsonl")
            );
    }
    CONFIG_FILES.iter().any(|k| {
        key == *k
            || key.strip_prefix(k).is_some_and(|s| {
                s == ".corrupt" || s.strip_prefix(".corrupt-").is_some_and(valid_id)
            })
    })
}

fn inventory(root: &Path, hash: bool) -> Result<Index> {
    let mut found = BTreeMap::new();
    for area in ["", "archive", "pool"] {
        let dir = root.join(area);
        if !files::exists(&dir)? {
            continue;
        }
        for entry in fs::read_dir(&dir).map_err(files::error)? {
            let entry = entry.map_err(files::error)?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let key = if area.is_empty() {
                name
            } else {
                format!("{area}/{name}")
            };
            if !managed(&key) {
                continue;
            }
            let path = entry.path();
            files::safe(&path)?;
            let meta = entry.metadata().map_err(files::error)?;
            if !meta.is_file() {
                return Err("业务文件类型异常，请检查数据目录".into());
            }
            let value = if hash {
                transfer(&path, std::io::sink())?
            } else {
                Entry {
                    bytes: meta.len(),
                    sha256: String::new(),
                }
            };
            found.insert(key, value);
        }
    }
    Ok(found)
}

fn inspect(root: &Path, index: &Index) -> Result<Stats> {
    let mut s = Stats {
        warnings: settings::inspect(root)?,
        ..Stats::default()
    };
    for path in index.keys() {
        let Some((dir, name)) = path.split_once('/') else {
            continue;
        };
        if name.ends_with(".json.migrated") {
            s.migrated_files += 1;
            continue;
        }
        let Some((date, ext)) = name.rsplit_once('.').filter(|(d, _)| archive::date_ok(d)) else {
            s.warnings
                .push(format!("{dir} 中有未识别文件，已原样备份，未计入记录"));
            continue;
        };
        let invalid = match (dir, ext) {
            ("archive", "json" | "jsonl") => {
                if ext == "json" && index.contains_key(&format!("archive/{date}.jsonl")) {
                    s.shadowed_json += 1;
                    continue;
                }
                if ext == "jsonl" && index[path].bytes == 0 {
                    s.warnings.push(format!(
                        "{path} 为零字节，无法区分空快照和异常截断。已保留原件并暂停回退旧 JSON，请核对原文件或备份"
                    ));
                }
                if ext == "json" {
                    s.json_days += 1
                } else {
                    s.jsonl_days += 1;
                }
                let rows = archive::scan(&root.join(path), date)?;
                if rows.repaired > 0 {
                    s.repaired_utf16 += rows.repaired;
                    s.warnings.push(format!("{path} 中有 {} 个孤立 UTF-16 码元。可匹配原文的截断标题已补全，其他位置显示替代字符，原件已保留",rows.repaired));
                }
                s.archive_count += rows.items.len();
                s.days += usize::from(!rows.items.is_empty());
                rows.invalid
            }
            ("pool", "jsonl") => {
                let (count, invalid, _) = archive::scan_pool(&root.join(path), |_| {})?;
                s.pool_count += count;
                invalid
            }
            _ => {
                s.warnings
                    .push(format!("{dir} 中有未经识别的格式，已原样备份，未计入记录"));
                continue;
            }
        };
        if invalid > 0 {
            s.skipped += invalid;
            let unit = if ext == "json" {
                "项或文件（整份损坏时记录数未知）"
            } else {
                "行"
            };
            s.warnings.push(format!(
                "{path} 中有 {invalid} {unit}无法识别，原件保留，请核对原文件或选择完整备份"
            ));
        }
    }
    Ok(s)
}

fn space(dir: &Path, required: u64) -> Result<()> {
    #[cfg(windows)]
    {
        use std::{os::windows::ffi::OsStrExt, ptr::null_mut};
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let path: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut free = 0;
        // SAFETY: path 以 NUL 结尾，free 为可写输出，其他两个输出按 API 约定可为空。
        let ok = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, null_mut(), null_mut()) };
        if ok == 0 {
            return Err("无法查询磁盘剩余空间，请检查目录权限".into());
        }
        if free < required.saturating_add(1_048_576) {
            return Err("磁盘空间不足，无法安全完成备份或恢复，请释放空间后重试".into());
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::{mem::MaybeUninit, os::fd::AsRawFd};
        let file = files::read(dir)?;
        let mut stat = MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: fstatfs initializes the supplied structure on success.
        if unsafe { libc::fstatfs(file.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            return Err("无法查询磁盘剩余空间，请检查目录权限".into());
        }
        // SAFETY: the call above succeeded.
        let stat = unsafe { stat.assume_init() };
        let free = stat.f_bavail.saturating_mul(u64::from(stat.f_bsize));
        if free < required.saturating_add(1_048_576) {
            return Err("磁盘空间不足，无法安全完成备份或恢复，请释放空间后重试".into());
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (dir, required);
    Ok(())
}

fn summary(id: &str, m: &Manifest) -> Value {
    json!({"id":id,"createdAt":m.created_at,"bytes":sizes(&m.entries),"files":m.entries.len(),
        "archiveCount":m.stats.archive_count,"poolCount":m.stats.pool_count,"skipped":m.stats.skipped,
        "warnings":m.stats.warnings})
}

fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn snapshot(store: &Store, id: &str) -> Result<PathBuf> {
    if !valid_id(id) {
        return Err("无效备份编号".into());
    }
    let path = store.backups.join(id);
    files::safe(&path)?;
    Ok(path)
}

fn manifest(store: &Store, id: &str) -> Result<Manifest> {
    let folder = snapshot(store, id)?;
    let raw = files::get(&folder.join("manifest.json"))?.ok_or("找不到指定备份清单")?;
    if format!("{:x}", Sha256::digest(&raw)) != id {
        return Err("备份清单校验失败，请选择其他备份".into());
    }
    let mut manifest: Manifest = serde_json::from_slice(&raw).map_err(|_| "备份清单损坏")?;
    if manifest.schema != SCHEMA {
        return Err("备份格式版本不兼容".into());
    }
    manifest.entries.retain(|key, _| managed(key));
    Ok(manifest)
}

fn verify(store: &Store, id: &str) -> Result<Manifest> {
    let m = manifest(store, id)?;
    let data = snapshot(store, id)?.join("data");
    if !files::exists(&data)? || inventory(&data, true)? != m.entries {
        return Err("备份文件缺失或 SHA-256 校验失败，请选择完整备份".into());
    }
    Ok(m)
}

fn available(store: &Store) -> Result<Vec<(String, Manifest)>> {
    let mut backups = Vec::new();
    if files::exists(&store.backups)? {
        for dir in fs::read_dir(&store.backups).map_err(files::error)? {
            let dir = dir.map_err(files::error)?;
            let Some(id) = dir
                .file_name()
                .to_str()
                .map(str::to_owned)
                .filter(|s| valid_id(s))
            else {
                continue;
            };
            if let Ok(m) = manifest(store, &id) {
                backups.push((id, m));
            }
        }
    }
    backups.sort_by(|a, b| b.1.created_at.cmp(&a.1.created_at));
    Ok(backups)
}

fn prepare(store: &Store) -> Result<()> {
    files::make_dir(&store.backups)?;
    let data = store.root.canonicalize().map_err(files::error)?;
    let backups = store.backups.canonicalize().map_err(files::error)?;
    if data.starts_with(&backups) || backups.starts_with(&data) {
        return Err("备份目录必须独立于业务数据目录".into());
    }
    Ok(())
}

fn copy_verified(from: &Path, to: &Path, expected: &Entry, stage: Option<&Path>) -> Result<()> {
    files::atomic_in(to, stage, |out| {
        #[cfg(test)]
        if stage.is_some() {
            tests::interrupt_if_armed(out);
        }
        if transfer(from, out)? != *expected {
            return Err("复制时检测到原文件变化，请关闭其他程序并重试".into());
        }
        Ok(())
    })
}

fn create(store: &Store, index: Index) -> Result<(String, Manifest)> {
    prepare(store)?;
    for (id, m) in available(store)? {
        if index == m.entries && verify(store, &id).is_ok() {
            return Ok((id, m));
        }
    }
    space(&store.backups, sizes(&index))?;
    let mut builder = tempfile::Builder::new();
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let temp = builder
        .prefix(".creating-")
        .tempdir_in(&store.backups)
        .map_err(files::error)?;
    let data = temp.path().join("data");
    files::make_dir(&data)?;
    for (name, expected) in &index {
        copy_verified(&store.root.join(name), &data.join(name), expected, None)?;
    }
    let stats = inspect(&data, &index)?;
    if inventory(&data, true)? != index
        || inventory(&store.root, true)? != index
        || inspect(&store.root, &index)? != stats
    {
        return Err("备份前后文件或记录数量不一致，请关闭其他实例后重试".into());
    }
    let m = Manifest {
        schema: SCHEMA,
        version: crate::VERSION.to_owned(),
        created_at: archive::now(),
        entries: index,
        stats,
    };
    let bytes = serde_json::to_vec_pretty(&m).map_err(|_| "备份清单生成失败")?;
    let id = format!("{:x}", Sha256::digest(&bytes));
    files::write_bytes(&temp.path().join("manifest.json"), &bytes)?;
    fs::rename(temp.path(), snapshot(store, &id)?).map_err(files::error)?;
    #[cfg(target_os = "macos")]
    files::sync_directory(&store.backups)?;
    let checked = verify(store, &id)?;
    Ok((id, checked))
}

// 恢复事务中任意时刻，每个受管文件只能等于恢复前或目标副本。出现新写入时停下，
// 不能用旧备份覆盖用户后来添加的记录；重启时可安全地回滚到恢复前的快照。
fn install(store: &Store, before: &Manifest, target: &Manifest, target_id: &str) -> Result<()> {
    let live = inventory(&store.root, true)?;
    if before
        .entries
        .keys()
        .any(|k| target.entries.contains_key(k) && !live.contains_key(k))
    {
        return Err("恢复前后应同时存在的文件已经消失，请检查原目录和备份后再继续".into());
    }
    for (k, v) in &live {
        if before.entries.get(k) != Some(v) && target.entries.get(k) != Some(v) {
            return Err(
                "恢复期间检测到新的业务数据，已停止覆盖，请保留原目录与两份备份并核对".into(),
            );
        }
    }
    space(&store.root, sizes(&target.entries))?;
    let data = snapshot(store, target_id)?.join("data");
    let staging = store.root.join("migration/restore-work");
    for (k, v) in &target.entries {
        if live.get(k) != Some(v) {
            copy_verified(&data.join(k), &store.root.join(k), v, Some(&staging))?;
        }
    }
    for k in live.keys() {
        if !target.entries.contains_key(k) {
            files::remove(&store.root.join(k))?;
        }
    }
    if inventory(&store.root, true)? != target.entries {
        return Err("恢复结果校验失败，两个版本的备份均已保留".into());
    }
    Ok(())
}

fn recover(store: &Store) -> Result<()> {
    let path = store.root.join("migration/recovery.json");
    if !files::exists(&path)? {
        return Ok(());
    }
    let journal = files::read_json(&path)?;
    let source = journal["before"].as_str().ok_or("缺少恢复前的备份编号")?;
    let target = journal["target"].as_str().ok_or("缺少目标备份编号")?;
    let before = verify(store, source)?;
    let to = manifest(store, target)?;
    install(store, &to, &before, source)?;
    files::remove(&path)
}

fn migrate(store: &Store, electron_backup: Option<&str>) -> Result {
    let path = store.root.join("migration/state.json");
    let mut last_checked = Value::Null;
    if files::exists(&path)? {
        let state = files::read_json(&path)?;
        if state["schema"] != SCHEMA {
            return Err("迁移记录版本不兼容，已保留原件，请核对应用版本".into());
        }
        if electron_backup.is_none()
            && matches!(
                state["status"].as_str(),
                Some("fresh" | "completed" | "partial")
            )
        {
            return Ok(state);
        }
        last_checked = state["checkedAt"].clone();
    }
    let index = inventory(&store.root, true)?;
    let legacy = electron_backup.is_some() || !index.is_empty();
    let file_count = index.len();
    let bytes = sizes(&index);
    let (id, stats) = if let Some(id) = electron_backup {
        let checked = verify(store, id)?;
        if checked.entries != index {
            return Err("旧版业务文件与升级前备份不一致，已停止迁移，请重新备份后再试".into());
        }
        let stats = inspect(&store.root, &index)?;
        if inspect(&snapshot(store, id)?.join("data"), &index)? != stats
            || inventory(&store.root, true)? != index
        {
            return Err("兼容检查时数据库发生变化，已保留旧版与备份，请关闭其他实例后重试".into());
        }
        (id.to_owned(), stats)
    } else if legacy {
        let (id, m) = create(store, index)?;
        (id, m.stats)
    } else {
        (String::new(), Stats::default())
    };
    let status = if !legacy {
        "fresh"
    } else if stats.warnings.is_empty() {
        "completed"
    } else {
        "partial"
    };
    // 同一备份可能对应多次 Electron 重装。每次检查发布独立报告，最后才原子替换
    // state.json。上次的 ack.txt 仅适用于旧时间，安装器回滚只需还原状态文件。
    let mut stamp = chrono::Utc::now();
    let (checked_at, report_id, report) = loop {
        let at = stamp.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
        let name = format!("{:x}", Sha256::digest(format!("{id}/{at}")));
        let path = store
            .root
            .join("migration/reports")
            .join(format!("{name}.json"));
        if last_checked != at && !files::exists(&path)? {
            break (at, name, path);
        }
        stamp += chrono::Duration::nanoseconds(1);
    };
    let mut state = serde_json::to_value(stats).map_err(|_| "迁移报告生成失败")?;
    state["schema"] = json!(SCHEMA);
    state["version"] = json!(crate::VERSION);
    state["legacy"] = json!(legacy);
    state["backupId"] = json!(id);
    state["backupDir"] = json!(store.backups);
    state["files"] = json!(file_count);
    state["bytes"] = json!(bytes);
    if legacy {
        state["manifestPath"] = json!(snapshot(store, &id)?.join("manifest.json"));
    }
    state["originalDir"] = json!(store.root);
    state["reportId"] = json!(report_id);
    state["reportPath"] = json!(report);
    state["checkedAt"] = json!(checked_at);
    state["status"] = json!(status);
    state["strategy"] = json!(
        "兼容读取，JSONL 优先，包括空快照。旧 JSON 与 .migrated 原样保留，不重复导入。自建附件和子目录留在原处，不参与备份恢复。"
    );
    files::write_json(&report, &state)?;
    files::write_json(&path, &state)?;
    Ok(state)
}

impl Store {
    pub fn preflight(&self) -> Result {
        self.run(|_| {
            prepare(self)?;
            let index = inventory(&self.root, true)?;
            let size = sizes(&index);
            space(&self.backups, size)?;
            Ok(json!({"ok":true,"bytes":size,"files":index.len(),"legacy":!index.is_empty()}))
        })
    }
    pub fn backup(&self) -> Result {
        self.run(|_| {
            #[cfg(target_os = "macos")]
            settings::protect_profile(&self.root)?;
            let (id, m) = create(self, inventory(&self.root, true)?)?;
            Ok(summary(&id, &m))
        })
    }
    pub fn verify(&self, id: &str) -> Result {
        self.run(|_| Ok(summary(id, &verify(self, id)?)))
    }
    pub fn migrate(&self) -> Result {
        self.transact(true, |cache| {
            *cache = archive::Cache::default();
            recover(self)?;
            #[cfg(target_os = "macos")]
            settings::protect_profile(&self.root)?;
            match migrate(self, None) {
                Ok(value) => Ok(value),
                Err(e) => {
                    let reason = json!({"status":"failed","checkedAt":archive::now(),"reason":e});
                    let _ = files::write_json(
                        &self.root.join("migration/reports/last-failure.json"),
                        &reason,
                    );
                    Err(e)
                }
            }
        })
    }

    /// 仅供已确认 Electron 来源的安装事务在切换成功后使用。复用切换前已校验的快照。
    pub fn migrate_legacy(&self, id: &str) -> Result {
        self.run(|cache| {
            *cache = archive::Cache::default();
            migrate(self, Some(id))
        })
    }

    pub fn report(&self) -> Result {
        self.run(|_| {
            let dir = self.root.join("migration");
            let state = files::read_json(&dir.join("state.json"))?;
            let fallback = match state["backupId"].as_str() {
                Some("") if state["status"] == "fresh" => "fresh".to_owned(),
                Some(id) if valid_id(id) => id.to_owned(),
                _ => return Err("迁移报告编号异常，请检查数据目录".into()),
            };
            let name = match state.get("reportId") {
                Some(v) => v
                    .as_str()
                    .filter(|s| valid_id(s))
                    .ok_or("迁移报告编号无效")?,
                None => &fallback,
            };
            files::read_json(&dir.join("reports").join(format!("{name}.json")))
        })
    }

    /// 缺失、无效的确认文件只会使迁移提示再次出现。不要追随重解析点。
    pub fn acknowledged(&self, state: &Value) -> bool {
        state["checkedAt"].as_str().is_some_and(|time| {
            !time.is_empty()
                && files::read_json(&self.root.join("migration/ack.txt"))
                    .is_ok_and(|v| v.as_str() == Some(time))
        })
    }

    /// 迟到的旧对话框不能确认后来发生的迁移。写入统一的 JSON 字符串，便于启动时比较。
    pub fn acknowledge(&self, checked_at: &str) -> Result {
        self.run(|_| {
            let dir = self.root.join("migration");
            let state = files::read_json(&dir.join("state.json"))?;
            let current = state["checkedAt"]
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or("迁移时间缺失")?;
            let encoded = state["checkedAt"].to_string();
            if current != checked_at && encoded != checked_at {
                return Err("迁移记录已变更，请刷新后重新确认".into());
            }
            files::write_bytes(&dir.join("ack.txt"), encoded.as_bytes())?;
            Ok(json!({"ok":true}))
        })
    }

    /// 仅在用户明确确认且所有采集、配置及会话写入已暂停后调用。
    pub fn restore(&self, id: &str) -> Result {
        self.run(|cache| {
            let target = verify(self, id)?;
            #[cfg(target_os = "macos")]
            settings::protect_profile(&self.root)?;
            let (previous, before) = create(self, inventory(&self.root, true)?)?;
            space(&self.root, sizes(&target.entries))?;
            let journal = self.root.join("migration/recovery.json");
            files::write_json(&journal, &json!({"before":previous,"target":id}))?;
            *cache = archive::Cache::default();
            if let Err(e) = install(self, &before, &target, id) {
                let message = match recover(self) {
                    Ok(()) => format!("{e}，已恢复为操作前的数据"),
                    Err(msg) => format!("{e}。回滚尚未完成，{msg}。请关闭文件占用并重启应用"),
                };
                return Err(message);
            }
            files::remove(&journal)?;
            Ok(json!({
                "ok":true,
                "id":id,
                "before":previous,
                "archiveCount":target.stats.archive_count,
                "poolCount":target.stats.pool_count,
                "warnings":target.stats.warnings
            }))
        })
    }
    pub fn status(&self) -> Result {
        self.run(|cache| {
            let days = archive::list(&self.root, cache)?;
            let count = days.iter().filter_map(|d| d["count"].as_u64()).sum::<u64>();
            let backups = available(self)?
                .into_iter()
                .map(|(id, m)| summary(&id, &m))
                .collect::<Vec<_>>();
            let latest = backups
                .first()
                .map(|v| v["createdAt"].clone())
                .unwrap_or(Value::Null);
            let state = self.root.join("migration/state.json");
            let migration = if files::exists(&state)? {
                files::read_json(&state)?
            } else {
                json!({"status":"pending"})
            };
            let bytes = sizes(&inventory(&self.root, false)?);
            Ok(
                json!({"version":crate::VERSION,"dataDir":self.root,"backupDir":self.backups,
                "archiveCount":count,"dataBytes":bytes,"lastBackupAt":latest,"backups":backups,
                "migration":migration}),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, fs::File, process::Command};
    thread_local! {static FAIL_AFTER:Cell<usize>=const{Cell::new(0)};}

    // 仅测试二进制内可触发。直接退出进程，故意不运行 NamedTempFile 和锁的析构函数。
    pub(super) fn interrupt_if_armed(out: &mut File) {
        FAIL_AFTER.with(|left| {
            if left.get() == 1 {
                out.write_all(b"{\"title\":\"partial").unwrap();
                out.sync_all().unwrap();
                std::process::exit(81)
            }
            left.set(left.get().saturating_sub(1));
        })
    }

    #[test]
    fn interrupted_copy_restarts_from_verified_snapshot() {
        let root = std::env::current_dir().unwrap().join("out/qa-storage");
        fs::create_dir_all(&root).unwrap();
        let open = |p: &Path| Store::new(p.join("source"), p.join("backups"));
        if let Some(dir) = std::env::var_os("SEARCH_AGENT_RESTORE_EXIT_TEST") {
            let dir = PathBuf::from(dir);
            assert_eq!(dir.parent(), Some(root.as_path()));
            assert!(
                dir.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".tmp")
            );
            let s = open(&dir);
            let id = fs::read_to_string(dir.join("restore-id")).unwrap();
            FAIL_AFTER.with(|left| left.set(2));
            s.restore(&id).unwrap();
            panic!("中断测试未在第二个文件退出");
        }
        let tmp = tempfile::tempdir_in(&root).unwrap();
        let s = open(tmp.path());
        fs::create_dir_all(s.root().join("archive")).unwrap();
        let file = s.root().join("archive/2025-01-01.jsonl");
        let settings = s.root().join("agent-settings.json");
        fs::write(&settings, br#"{"model":"old"}"#).unwrap();
        fs::write(&file, br#"{"title":"old"}"#).unwrap();
        let target = s.backup().unwrap();
        fs::write(
            tmp.path().join("restore-id"),
            target["id"].as_str().unwrap(),
        )
        .unwrap();
        fs::write(&settings, br#"{"model":"new"}"#).unwrap();
        fs::write(&file, br#"{"title":"new"}"#).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage::backup::tests::interrupted_copy_restarts_from_verified_snapshot",
            ])
            .env("SEARCH_AGENT_RESTORE_EXIT_TEST", tmp.path())
            .status()
            .unwrap();
        assert_eq!(child.code(), Some(81));
        assert_eq!(files::read_json(&settings).unwrap()["model"], "old");
        assert_eq!(files::read_json(&file).unwrap()["title"], "new");
        assert!(s.root().join("migration/recovery.json").exists());
        assert!(
            fs::read_dir(s.root().join("migration/restore-work"))
                .unwrap()
                .count()
                > 0
        );
        let reopened = open(tmp.path());
        reopened.migrate().unwrap();
        assert_eq!(reopened.settings().unwrap()["model"], "new");
        assert_eq!(
            reopened.read_day("2025-01-01").unwrap()["items"][0]["title"],
            "new"
        );
        assert!(!s.root().join("migration/recovery.json").exists());
        assert_eq!(fs::read_dir(s.root().join("archive")).unwrap().count(), 1);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn insufficient_space_fails_before_creating_any_backup() {
        let root = std::env::current_dir().unwrap().join("out/qa-storage");
        std::fs::create_dir_all(&root).unwrap();
        let tmp = tempfile::tempdir_in(root).unwrap();
        assert!(
            super::space(tmp.path(), u64::MAX)
                .unwrap_err()
                .contains("空间不足")
        );
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }
}
