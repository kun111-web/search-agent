//! 同步存储层。调用方在工作线程内执行磁盘操作，同一路径复用 Store 的克隆。
//! 普通业务与恢复互斥，未完成的恢复须在启动期由 migrate 重试。
mod archive;
mod backup;
pub mod dedup;
mod export;
mod files;
mod legacy;
mod settings;

use serde_json::Value;
use std::{
    fs::OpenOptions,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

type Result<T = Value> = std::result::Result<T, String>;

#[derive(Clone)]
pub struct Store {
    root: PathBuf,
    backups: PathBuf,
    cache: Arc<Mutex<archive::Cache>>,
}

impl Store {
    pub fn new(root: PathBuf, backups: PathBuf) -> Self {
        Self {
            root,
            backups,
            cache: Arc::default(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn backups(&self) -> &Path {
        &self.backups
    }

    fn transact(&self, recover: bool, f: impl FnOnce(&mut archive::Cache) -> Result) -> Result {
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| "存储任务异常中断，请重启应用")?;
        let dir = self.root.join("migration");
        files::make_dir(&dir)?;
        let lock = dir.join("storage.lock");
        files::safe(&lock)?;
        let guard = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock)
            .map_err(files::error)?;
        guard
            .try_lock()
            .map_err(|_| "数据目录正被其他实例使用，请关闭其他窗口后重试")?;
        if !recover && files::exists(&dir.join("recovery.json"))? {
            return Err("备份恢复尚未完成，请退出后重新启动以继续恢复".into());
        }
        let result = f(&mut cache);
        if result.is_err() {
            *cache = archive::Cache::default();
        }
        result
    }

    fn run(&self, f: impl FnOnce(&mut archive::Cache) -> Result) -> Result {
        self.transact(false, f)
    }
}
