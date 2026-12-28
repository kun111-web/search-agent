//! Undo metadata held in the same durable journal as the program switch.
use crate::{
    atomic,
    identity::{check_path, hash},
    platform::Paths,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{fs, io, os::windows::io::AsRawHandle, path::Path};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
};

#[derive(Serialize, Deserialize)]
pub struct MigrationUndo {
    before: Option<Vec<u8>>,
    backup_id: String,
}

impl MigrationUndo {
    pub fn capture(paths: &Paths, id: &str) -> Result<Self> {
        let path = paths.data.join(r"migration\state.json");
        check_path(&path)?;
        let before = if path.try_exists()? {
            Some(fs::read(&path)?)
        } else {
            None
        };
        Ok(Self {
            before,
            backup_id: id.into(),
        })
    }
    pub fn restore(&self, paths: &Paths, version: &str) -> Result<()> {
        let dir = paths.data.join("migration");
        let path = dir.join("state.json");
        check_path(&path)?;
        let current = if path.try_exists()? {
            Some(fs::read(&path)?)
        } else {
            None
        };
        if current == self.before {
            return Ok(());
        }
        // Don't roll back a later state written by a different operation.
        if let Some(bytes) = current {
            let state: serde_json::Value = serde_json::from_slice(&bytes)?;
            let id = state["backupId"].as_str().context("无法核对迁移状态编号")?;
            let fresh = id.is_empty() && state["status"] == "fresh";
            ensure!(
                state["version"] == version
                    && (fresh
                        || (id == self.backup_id
                            && id.len() == 64
                            && id.bytes().all(|c| c.is_ascii_hexdigit()))),
                "迁移状态已由另一操作更新，已保留已有状态和报告"
            );
            let report = Path::new(state["reportPath"].as_str().context("缺少迁移报告位置")?);
            let expected = dir
                .join("reports")
                .join(report.file_name().context("报告文件名无效")?);
            ensure!(report == expected, "迁移报告路径异常");
            check_path(&expected)?;
            ensure!(
                fs::read(expected)? == bytes,
                "迁移报告与状态不一致，已保留现场"
            );
        }
        if let Some(original) = &self.before {
            atomic(&path, original)?;
        } else {
            fs::remove_file(&path)?;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize, PartialEq)]
pub struct Incoming {
    volume: u32,
    index: u64,
    expected_bytes: u64,
}

impl Incoming {
    pub fn identify(file: &fs::File, expected_bytes: u64) -> Result<Self> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file outlives this call, and info is a writable Win32 structure.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error()).context("无法获取暂存文件标识");
        }
        let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
        ensure!(
            info.nNumberOfLinks == 1 && index != 0,
            "无法确认暂存文件的独立归属"
        );
        Ok(Self {
            volume: info.dwVolumeSerialNumber,
            index,
            expected_bytes,
        })
    }

    pub fn quarantine(&self, paths: &Paths, path: &Path, digest: &str) -> Result<()> {
        check_path(path)?;
        let file = fs::File::open(path)?;
        ensure!(
            file.metadata()?.len() < self.expected_bytes
                && Self::identify(&file, self.expected_bytes)? == *self,
            "临时安装文件已被替换，请保留现场并核对目录"
        );
        drop(file);
        // The installation directory may be on another drive; never overwrite a
        // pre-existing file. Kept fragments are data and cannot be run as EXEs.
        let recovery = tempfile::Builder::new()
            .prefix("incomplete-")
            .tempdir_in(&paths.state)?
            .keep();
        let dest = recovery.join("payload.partial");
        check_path(&dest)?;
        match fs::rename(path, &dest) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                let mut out = fs::File::create_new(&dest)?;
                io::copy(&mut fs::File::open(path)?, &mut out)?;
                out.sync_all()?;
                drop(out);
                ensure!(
                    hash(&dest)? == digest && hash(path)? == digest,
                    "跨磁盘保留暂存文件时校验失败"
                );
                fs::remove_file(path)?;
            }
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }
}
