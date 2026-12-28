//! Win32 window lifetime, shortcuts, file dialogs and the clipboard.
use crate::app::dispatch;
use anyhow::{Context, Result, ensure};
use search_agent::webview::View;
use std::{
    fs::OpenOptions,
    path::{Path, PathBuf},
};
use webview2_com::{AcceleratorKeyPressedEventHandler, Microsoft::Web::WebView2::Win32::*};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{DataExchange::*, LibraryLoader::GetModuleHandleW, Memory::*},
        UI::{
            Controls::Dialogs::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::ShellExecuteW,
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, PCWSTR, PWSTR, w},
};

const CLASS: PCWSTR = w!("SearchAgent.Rust.Fresh");
pub const WAKE: u32 = WM_APP + 1;
const RESTORE: u32 = WM_APP + 2;
pub const SESSION_TIMER: usize = 11;
pub const ORB_TIMER: usize = 12;
pub const STATUS_TIMER: usize = 13;
pub const RETRY_TIMER: usize = 14;
pub const START_TIMER: usize = 15;
pub const PANEL_TIMER: usize = 16;

pub fn lock(root: &Path, isolated: bool) -> Result<Option<std::fs::File>> {
    std::fs::create_dir_all(root)?;
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("desktop.lock"))
        .context("无法打开应用数据锁")?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => {
            if !isolated {
                unsafe {
                    if let Ok(other) = FindWindowW(CLASS, PCWSTR::null()) {
                        let _ = PostMessageW(Some(other), RESTORE, WPARAM(0), LPARAM(0));
                    }
                }
            }
            Ok(None)
        }
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

pub fn scale(hwnd: HWND) -> f64 {
    unsafe { f64::from(GetDpiForWindow(hwnd).max(96)) / 96. }
}

pub fn work_area(at: POINT) -> (RECT, f64) {
    unsafe {
        let monitor = MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut dpi = 96;
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut 0);
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            (info.rcWork, f64::from(dpi.max(96)) / 96.)
        } else {
            (
                RECT {
                    right: 1280,
                    bottom: 720,
                    ..Default::default()
                },
                1.,
            )
        }
    }
}

pub fn cursor() -> POINT {
    let mut point = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut point);
    }
    point
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Application state is never borrowed from the re-entrant native callback.
    unsafe {
        let tool = (GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0) != 0;
        match msg {
            WM_CLOSE => {
                dispatch(move |a| {
                    if tool {
                        a.restore();
                    } else if !a.closing
                        && (a.files.idle()
                            || a.confirm_action(
                                "仍有未完成的下载。确认取消下载并退出 Search Agent 吗？",
                            ))
                    {
                        a.quit();
                    }
                });
                return LRESULT(0);
            }
            WM_QUERYENDSESSION => return LRESULT(1),
            WM_ENDSESSION if wp.0 != 0 => {
                dispatch(|a| a.quit());
                return LRESULT(0);
            }
            RESTORE => {
                dispatch(|a| a.restore());
                return LRESULT(0);
            }
            WM_SIZE if !tool => dispatch(|a| a.layout()),
            WM_MOVE if !tool => dispatch(|a| a.parent_moved()),
            WM_DISPLAYCHANGE => dispatch(|a| a.display_change()),
            WM_GETMINMAXINFO if !tool && lp.0 != 0 => {
                let mm = &mut *(lp.0 as *mut MINMAXINFO);
                let d = scale(hwnd);
                mm.ptMinTrackSize = POINT {
                    x: (880. * d) as i32,
                    y: (600. * d) as i32,
                };
                return LRESULT(0);
            }
            WM_DPICHANGED if lp.0 != 0 => {
                let rect = *(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
                dispatch(|a| a.display_change());
                return LRESULT(0);
            }
            WM_TIMER
                if matches!(
                    wp.0,
                    SESSION_TIMER
                        | ORB_TIMER
                        | STATUS_TIMER
                        | RETRY_TIMER
                        | START_TIMER
                        | PANEL_TIMER
                ) =>
            {
                dispatch(move |a| a.on_timer(wp.0));
                return LRESULT(0);
            }
            WM_ERASEBKGND if tool => return LRESULT(1),
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

pub struct Window(pub HWND);
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

pub fn windows(isolated: bool) -> Result<(Window, Window)> {
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let class = if isolated {
            w!("SearchAgent.Rust.QA")
        } else {
            CLASS
        };
        let icon = LoadIconW(Some(instance), PCWSTR(1usize as _)).unwrap_or_default();
        let wc = WNDCLASSW {
            hInstance: instance,
            lpszClassName: class,
            lpfnWndProc: Some(wndproc),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: icon,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as _),
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            anyhow::bail!("窗口注册失败");
        }
        let (r, d) = work_area(POINT::default());
        let width = ((1360. * d) as i32).min(r.right - r.left);
        let height = ((880. * d) as i32).min(r.bottom - r.top);
        let title = format!("{}  {}", search_agent::PROFILE_NAME, search_agent::VERSION);
        let main = Window(CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            &HSTRING::from(title),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            r.left + (r.right - r.left - width) / 2,
            r.top + (r.bottom - r.top - height) / 2,
            width,
            height,
            None,
            None,
            Some(instance),
            None,
        )?);
        let orb = Window(CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_NOACTIVATE,
            class,
            w!("Search Agent 悬浮球"),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            260,
            180,
            None,
            None,
            Some(instance),
            None,
        )?);
        SetLayeredWindowAttributes(orb.0, COLORREF(0), 255, LWA_ALPHA)?;
        let region = CreateRectRgn(0, 0, -1, -1);
        let blur = DWM_BLURBEHIND {
            dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
            fEnable: true.into(),
            hRgnBlur: region,
            ..Default::default()
        };
        let _ = DwmEnableBlurBehindWindow(orb.0, &blur);
        let _ = DeleteObject(region.into());
        Ok((main, orb))
    }
}

pub fn visible(hwnd: HWND, show: bool, activate: bool) {
    unsafe {
        let _ = ShowWindow(
            hwnd,
            if !show {
                SW_HIDE
            } else if !activate {
                SW_SHOWNOACTIVATE
            } else if IsIconic(hwnd).as_bool() {
                SW_RESTORE
            } else {
                SW_SHOW
            },
        );
        if show && activate {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

pub fn alert(owner: Option<HWND>, text: &str) {
    unsafe {
        MessageBoxW(
            owner,
            &HSTRING::from(text),
            w!("Search Agent"),
            MB_ICONINFORMATION | MB_OK,
        );
    }
}

pub fn confirm(owner: HWND, text: &str) -> bool {
    unsafe {
        MessageBoxW(
            Some(owner),
            &HSTRING::from(text),
            w!("Search Agent · 请确认"),
            MB_ICONWARNING | MB_YESNO | MB_DEFBUTTON2,
        ) == IDYES
    }
}

pub fn popup(owner: HWND, items: &[(usize, &str, bool)]) -> Result<usize> {
    unsafe {
        let m = CreatePopupMenu()?;
        let result = (|| {
            for &(id, label, enabled) in items {
                AppendMenuW(
                    m,
                    if id == 0 {
                        MF_SEPARATOR
                    } else if enabled {
                        MF_STRING
                    } else {
                        MF_STRING | MF_GRAYED
                    },
                    id,
                    &HSTRING::from(label),
                )?;
            }
            let pt = cursor();
            Ok(TrackPopupMenu(
                m,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN,
                pt.x,
                pt.y,
                None,
                owner,
                None,
            )
            .0 as usize)
        })();
        let _ = DestroyMenu(m);
        result
    }
}

pub fn save_dialog(owner: HWND, name: &str) -> Option<PathBuf> {
    unsafe {
        let mut file = [0u16; 4096];
        for (out, ch) in file.iter_mut().zip(name.encode_utf16()) {
            *out = ch;
        }
        let mut info = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: owner,
            lpstrFilter: w!(
                "Markdown (*.md)\0*.md\0CSV 表格 (*.csv)\0*.csv\0JSON (*.json)\0*.json\0"
            ),
            lpstrTitle: w!("导出归档"),
            lpstrDefExt: w!("md"),
            lpstrFile: PWSTR(file.as_mut_ptr()),
            nMaxFile: file.len() as u32,
            Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER,
            ..Default::default()
        };
        if !GetSaveFileNameW(&mut info).as_bool() {
            return None;
        }
        let n = file.iter().position(|c| *c == 0)?;
        Some(PathBuf::from(String::from_utf16(&file[..n]).ok()?))
    }
}

pub fn shell_open(path: &Path) -> Result<()> {
    ensure!(path.is_absolute() && path.exists(), "文件或目录不存在");
    unsafe {
        let result = ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(path.as_os_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        ensure!(result.0 as isize > 32, "Windows 无法打开此文件或目录");
    }
    Ok(())
}

pub fn copy(owner: HWND, text: &str) -> Result<()> {
    let buf: Vec<u16> = text.encode_utf16().chain([0]).collect();
    ensure!(
        buf.len() > 1 && buf.len() <= 2_000_000,
        "没有可复制的内容或文本过长"
    );
    unsafe {
        OpenClipboard(Some(owner)).context("系统剪贴板忙，请重试")?;
        let result = (|| {
            let h = GlobalAlloc(GMEM_MOVEABLE, buf.len() * 2)?;
            let ptr = GlobalLock(h).cast::<u16>();
            if ptr.is_null() {
                let _ = GlobalFree(Some(h));
                anyhow::bail!("剪贴板内存不足");
            }
            std::ptr::copy_nonoverlapping(buf.as_ptr(), ptr, buf.len());
            let _ = GlobalUnlock(h);
            if let Err(e) = EmptyClipboard().and_then(|_| SetClipboardData(13, Some(HANDLE(h.0)))) {
                let _ = GlobalFree(Some(h));
                return Err(e.into());
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}

pub fn shortcut(key: u32, ctrl: bool, shift: bool, alt: bool) -> Option<&'static str> {
    Some(match (key, ctrl, shift, alt) {
        (0x54, true, false, false) => "tabs:create",
        (0x57, true, false, false) => "tabs:close",
        (0x4c, true, false, false) => "nav:address",
        (0x52, true, false, false) | (0x74, false, false, false) => "nav:reload",
        (0x52, true, true, false) | (0x74, true, false, false) => "nav:force",
        (0xbb | 0x6b, true, _, false) => "nav:zoom-in",
        (0xbd | 0x6d, true, _, false) => "nav:zoom-out",
        (0x30 | 0x60, true, false, false) => "nav:zoom-reset",
        (0x41, true, true, false) => "collector:show",
        (0x43, true, true, false) => "page:collect",
        (0x4d, true, true, false) => "orb:minimize",
        (0x49, true, true, false) => "page:devtools",
        (0x25, false, false, true) => "nav:back",
        (0x27, false, false, true) => "nav:forward",
        (0x24, false, false, true) => "nav:home",
        (0x09, true, false, false) => "tabs:next",
        (0x09, true, true, false) => "tabs:previous",
        _ => return None,
    })
}

pub fn accelerators(view: &View) -> Result<()> {
    unsafe {
        view.control.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(|_, args| {
                if let Some(a) = args {
                    let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                    let mut key = 0;
                    a.KeyEventKind(&mut kind)?;
                    a.VirtualKey(&mut key)?;
                    if matches!(
                        kind,
                        COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                            | COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                    ) {
                        let down = |k: VIRTUAL_KEY| GetKeyState(k.0 as i32) < 0;
                        if let Some(command) =
                            shortcut(key, down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU))
                        {
                            a.SetHandled(true)?;
                            dispatch(move |app| app.shortcut(command));
                        }
                    }
                }
                Ok(())
            })),
            &mut 0,
        )?;
    }
    Ok(())
}
