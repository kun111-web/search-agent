use super::Result;
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
};
use tempfile::NamedTempFile;

pub(super) fn error(e: io::Error) -> String {
    match e.kind() {
        io::ErrorKind::PermissionDenied => {
            "文件无访问权限或已被占用，请关闭相关程序并检查目录权限".into()
        }
        io::ErrorKind::StorageFull => "可用磁盘空间不足，请释放磁盘空间后重试".into(),
        _ => format!("本地数据操作失败，请检查磁盘、权限和文件占用（{}）", e),
    }
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    let m = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(error(e)),
    };
    check_metadata(&m)?;
    Ok(Some(m))
}

pub(super) fn check_metadata(m: &fs::Metadata) -> Result<()> {
    #[cfg(windows)]
    let link = {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
    };
    #[cfg(not(windows))]
    let link = m.is_symlink();
    if link {
        return Err("数据或备份路径包含链接或重解析点，已停止访问，请改用普通目录".into());
    }
    Ok(())
}

pub(super) fn safe(path: &Path) -> Result<()> {
    if path
        .components()
        .any(|p| matches!(p, std::path::Component::ParentDir))
    {
        return Err("无效路径，请勿使用相对上级目录".into());
    }
    for ancestor in path
        .ancestors()
        .filter(|p| !p.as_os_str().is_empty())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        metadata(ancestor)?;
    }
    Ok(())
}

pub(super) fn exists(path: &Path) -> Result<bool> {
    safe(path)?;
    path.try_exists().map_err(error)
}

pub(super) fn make_dir(path: &Path) -> Result<()> {
    safe(path)?;
    if path.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(path).map_err(error)?;
    safe(path)
}

pub(super) fn get(path: &Path) -> Result<Option<Vec<u8>>> {
    if !exists(path)? {
        return Ok(None);
    }
    fs::read(path).map(Some).map_err(error)
}

pub(super) fn read_json(path: &Path) -> Result<Value> {
    let raw = get(path)?.ok_or("未找到所需的数据文件")?;
    parse(&raw).ok_or_else(|| "数据格式损坏，请检查原文件或选择其他备份".into())
}

pub(super) fn parse(raw: &[u8]) -> Option<Value> {
    serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw)).ok()
}

pub(super) fn atomic(path: &Path, write: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    atomic_in(path, None, write)
}

pub(super) fn atomic_in(
    path: &Path,
    stage: Option<&Path>,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    let parent = path.parent().ok_or("缺少目标目录")?;
    make_dir(parent)?;
    safe(path)?;
    if let Some(dir) = stage {
        make_dir(dir)?;
    }
    let mut temp = NamedTempFile::new_in(stage.unwrap_or(parent)).map_err(error)?;
    write(temp.as_file_mut())?;
    temp.as_file().sync_all().map_err(error)?;
    temp.persist(path).map_err(|e| error(e.error))?;
    Ok(())
}

pub(super) fn write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic(path, |file| file.write_all(bytes).map_err(error))
}

pub(super) fn write_json(path: &Path, value: &Value) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| "数据序列化失败")?;
    write_bytes(path, &bytes)
}

pub(super) fn remove(path: &Path) -> Result<()> {
    if exists(path)? {
        fs::remove_file(path).map_err(error)?;
    }
    Ok(())
}
