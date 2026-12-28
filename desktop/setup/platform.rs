use crate::identity::*;
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs, io,
    path::{Path, PathBuf},
    ptr::null_mut,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{System::Com::*, UI::Shell::*},
    core::{HSTRING, Interface},
};
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::GetDiskFreeSpaceExW,
    System::{Diagnostics::ToolHelp::*, Threading::*},
    UI::WindowsAndMessaging::*,
};

pub struct Paths {
    pub state: PathBuf,
    pub data: PathBuf,
    pub backups: PathBuf,
    protected: Vec<PathBuf>,
    pub default: PathBuf,
    pub links: [PathBuf; 2],
    forbidden: Vec<PathBuf>,
    pub scope: Option<PathBuf>,
}
#[cfg(not(feature = "setup-qa"))]
fn known(id: &windows::core::GUID) -> Result<PathBuf> {
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None)?;
        let result = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        Ok(result?.into())
    }
}
impl Paths {
    pub fn new() -> Result<Self> {
        #[cfg(feature = "setup-qa")]
        let root = {
            let case = std::env::var("SEARCH_AGENT_SETUP_CASE").context("隔离安装缺少测试编号")?;
            ensure!(
                case.starts_with("case-")
                    && case.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
                "测试编号不合法"
            );
            // The end-to-end upgrade case shares a single disposable profile
            // with the desktop-qa driver. No caller-supplied paths or junctions.
            let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("out");
            let parent = if case.starts_with("case-resume-") {
                base.join("qa-rust").join("cases")
            } else {
                base.join("qa-setup")
            };
            let root = parent.join(case);
            check_path(&root)?;
            ensure!(root.is_dir(), "隔离测试目录不存在");
            root
        };
        #[cfg(feature = "setup-qa")]
        return Self::scoped(&root);
        #[cfg(not(feature = "setup-qa"))]
        Self::locations(
            None,
            known(&FOLDERID_LocalAppData)?,
            known(&FOLDERID_RoamingAppData)?,
            known(&FOLDERID_UserProgramFiles)?,
            known(&FOLDERID_Desktop)?,
            known(&FOLDERID_Programs)?,
            vec![
                known(&FOLDERID_Profile)?,
                known(&FOLDERID_Documents)?,
                known(&FOLDERID_Downloads)?,
                known(&FOLDERID_Windows)?,
                known(&FOLDERID_ProgramFiles)?,
                known(&FOLDERID_ProgramFilesX86)?,
            ],
        )
    }

    /// Private install transaction. Never uses the real profile, menu or registry.
    pub fn scoped(root: &Path) -> Result<Self> {
        check_path(root)?;
        ensure!(root.is_dir(), "隔离目录不存在");
        Self::locations(
            Some(root.to_owned()),
            root.join("Local"),
            root.join("Roaming"),
            root.join("Programs"),
            root.join("Desktop"),
            root.join("Menu"),
            vec![
                root.to_owned(),
                root.join("Documents"),
                root.join("Downloads"),
            ],
        )
    }

    fn locations(
        scope: Option<PathBuf>,
        local: PathBuf,
        roaming: PathBuf,
        programs: PathBuf,
        desktop: PathBuf,
        menu: PathBuf,
        mut forbidden: Vec<PathBuf>,
    ) -> Result<Self> {
        forbidden.extend([
            local.join("Search Agent"),
            local.clone(),
            roaming.clone(),
            programs.clone(),
            desktop.clone(),
            menu.clone(),
        ]);
        let mut protected = vec![local.join(search_agent::WEBVIEW_FOLDER)];
        {
            protected.extend([
                programs.join("Search Agent"),
                local.join("Search Agent"),
                local.join("Search Agent Setup"),
                local.join("Search Agent WebView2"),
                roaming.join("Search Agent"),
                roaming.join("Search Agent Backups"),
            ]);
        }
        let paths = Self {
            state: local.join(search_agent::SETUP_FOLDER),
            protected,
            data: roaming.join(search_agent::PROFILE_NAME),
            backups: roaming.join(search_agent::BACKUP_FOLDER),
            default: programs.join(search_agent::PROFILE_NAME),
            links: [
                desktop.join(search_agent::SHORTCUT),
                menu.join(search_agent::SHORTCUT),
            ],
            forbidden,
            scope,
        };
        for path in [&paths.data, &paths.backups, &paths.state] {
            check_path(path)?;
        }
        fs::create_dir_all(&paths.state)?;
        Ok(paths)
    }

    pub fn check_install(&self, dir: &Path) -> Result<()> {
        check_path(dir)?;
        if let Some(root) = &self.scope {
            ensure!(under(dir, root), "安装目标超出隔离范围");
        }
        ensure!(
            dir.file_name().is_some() && dir.as_os_str().len() < 175,
            "安装目录不能使用磁盘根目录或过长路径"
        );
        for protected in [&self.state, &self.data, &self.backups]
            .into_iter()
            .chain(&self.protected)
        {
            ensure!(
                !under(dir, protected) && !under(protected, dir),
                "安装路径与已有程序、备份、业务数据、浏览器资料或安装状态目录冲突"
            );
        }
        ensure!(
            !self.forbidden.iter().any(|p| under(p, dir)),
            "请在所选位置内另建独立的程序目录"
        );
        {
            // An empty child of a custom Electron installation can still be
            // removed by its uninstaller. Never consult or adopt its registry.
            for parent in dir.ancestors() {
                if self.scope.as_ref().is_some_and(|root| under(root, parent)) {
                    break;
                }
                // Short names can hide a protected profile component.
                if let Some(name) = parent.file_name()
                    && name.to_string_lossy().contains('~')
                    && parent.try_exists()?
                {
                    ensure!(
                        fs::canonicalize(parent)?
                            .file_name()
                            .is_some_and(|long| long.eq_ignore_ascii_case(name)),
                        "请使用完整目录名称，不能使用短路径别名"
                    );
                }
                if parent == dir {
                    continue;
                }
                ensure!(
                    !parent.join(APP).try_exists()? && !parent.join(UNINSTALL).try_exists()?,
                    "上级目录已有 Search Agent 程序，请另选独立目录"
                );
            }
        }
        Ok(())
    }
}

pub fn check_space(dir: &Path, bytes: u64) -> Result<()> {
    let folder = dir
        .ancestors()
        .find(|p| p.is_dir())
        .context("目标磁盘不可用")?;
    let path = HSTRING::from(folder.as_os_str());
    let mut available = 0;
    if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut available, null_mut(), null_mut()) } == 0 {
        return Err(io::Error::last_os_error()).context("无法读取安装磁盘容量");
    }
    ensure!(
        available > bytes + 8 * 1024 * 1024,
        "安装磁盘剩余空间不足，请先释放空间"
    );
    Ok(())
}

pub fn init_com() -> Result<()> {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? }
    Ok(())
}
pub fn existing_link(link: &Path, dir: &Path) -> Result<bool> {
    check_path(link)?;
    if !link.try_exists()? {
        return Ok(false);
    }
    unsafe {
        let shortcut: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let file: IPersistFile = shortcut.cast()?;
        file.Load(&HSTRING::from(link.as_os_str()), STGM_READ)?;
        let mut dest = [0u16; 1024];
        shortcut.GetPath(&mut dest, null_mut(), SLGP_RAWPATH.0 as u32)?;
        let path =
            String::from_utf16(&dest[..dest.iter().position(|n| *n == 0).unwrap_or(dest.len())])?;
        ensure!(
            same(Path::new(&path), &dir.join(APP)),
            "同名快捷方式指向其他程序，请先核对原有快捷方式"
        );
    }
    Ok(true)
}

pub fn set_link(link: &Path, dir: &Path, want: bool) -> Result<()> {
    if existing_link(link, dir)? == want {
        return Ok(());
    }
    if !want {
        fs::remove_file(link)?;
        return Ok(());
    }
    fs::create_dir_all(link.parent().context("快捷方式位置无效")?)?;
    unsafe {
        let shortcut: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shortcut.SetPath(&HSTRING::from(dir.join(APP).as_os_str()))?;
        shortcut.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
        let file: IPersistFile = shortcut.cast()?;
        file.Save(&HSTRING::from(link.as_os_str()), true)?;
    }
    ensure!(existing_link(link, dir)?, "未能验证快捷方式");
    Ok(())
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
fn matches_process(pid: u32, exe: &Path) -> bool {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let h = Handle(h);
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        QueryFullProcessImageNameW(h.0, 0, path.as_mut_ptr(), &mut len) != 0
            && same(
                Path::new(&String::from_utf16_lossy(&path[..len as usize])),
                exe,
            )
    }
}
pub fn running(exe: &Path) -> Result<bool> {
    unsafe {
        let raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error()).context("无法检查旧版进程");
        }
        let snap = Handle(raw);
        let mut p = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut valid = Process32FirstW(snap.0, &mut p);
        while valid != 0 {
            let name = String::from_utf16_lossy(
                &p.szExeFile[..p
                    .szExeFile
                    .iter()
                    .position(|v| *v == 0)
                    .unwrap_or(p.szExeFile.len())],
            );
            if name.eq_ignore_ascii_case(APP) && matches_process(p.th32ProcessID, exe) {
                return Ok(true);
            }
            valid = Process32NextW(snap.0, &mut p);
        }
        ensure!(GetLastError() == ERROR_NO_MORE_FILES, "检查旧版进程失败");
    }
    Ok(false)
}

unsafe extern "system" fn close_window(window: HWND, arg: LPARAM) -> i32 {
    unsafe {
        let exe = &*(arg as *const PathBuf);
        let mut pid = 0;
        GetWindowThreadProcessId(window, &mut pid);
        // The floating tool window maps WM_CLOSE to restoring the main window.
        // Never close it, a dialog, or an unrelated same-name executable.
        if GetWindow(window, GW_OWNER).is_null()
            && GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW == 0
            && matches_process(pid, exe)
        {
            PostMessageW(window, WM_CLOSE, 0, 0);
        }
    }
    1
}

pub fn close_app(dir: &Path) -> Result<()> {
    let exe = dir.join(APP);
    if !running(&exe)? {
        return Ok(());
    }
    // WM_CLOSE lets Electron save sessions, pool and cache before the last window quits.
    ensure!(
        unsafe { EnumWindows(Some(close_window), &exe as *const PathBuf as isize) } != 0,
        "无法通知旧版关闭，请手动退出后重试"
    );
    let start = Instant::now();
    while running(&exe)? {
        if start.elapsed() > Duration::from_secs(20) {
            bail!("程序仍在运行。请保存工作并退出 Search Agent 后重新安装。");
        }
        thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_locations_protect_both_profiles_and_custom_installations() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let paths = Paths::scoped(root)?;
        assert_eq!(paths.default, root.join(r"Programs\Search Agent Rust"));
        assert_eq!(paths.data, root.join(r"Roaming\Search Agent Rust"));
        assert_eq!(
            paths.backups,
            root.join(r"Roaming\Search Agent Rust Backups")
        );
        assert_eq!(paths.state, root.join(r"Local\Search Agent Rust Setup"));
        assert_eq!(
            paths.links,
            [
                root.join(r"Desktop\Search Agent Rust.lnk"),
                root.join(r"Menu\Search Agent Rust.lnk")
            ]
        );
        paths.check_install(&paths.default)?;
        for subdir in [
            r"Programs\SEARCH AGENT",
            r"Local\Search Agent",
            r"Local\Search Agent Setup",
            r"Local\Search Agent WebView2",
            r"Roaming\Search Agent",
            r"Roaming\Search Agent Backups",
            r"Local\Search Agent Rust Setup",
            r"Local\Search Agent Rust WebView2",
            r"Roaming\Search Agent Rust",
            r"Roaming\Search Agent Rust Backups",
        ] {
            let protected = root.join(subdir);
            assert!(paths.check_install(&protected).is_err(), "{subdir}");
            assert!(
                paths.check_install(&protected.join("child")).is_err(),
                "{subdir}"
            );
        }
        let custom = root.join("自选目录");
        fs::create_dir(&custom)?;
        let target = custom.join(r"empty\inside");
        paths.check_install(&target)?;
        for marker in [APP, UNINSTALL] {
            let file = custom.join(marker);
            fs::write(&file, b"protected")?;
            assert!(paths.check_install(&target).is_err());
            fs::remove_file(file)?;
        }
        Ok(())
    }
}
