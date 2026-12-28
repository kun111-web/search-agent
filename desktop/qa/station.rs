//! Optional desktop-qa mode. A new non-interactive Win32 window station owns
//! its own clipboard and desktop. Never change the interactive desktop. Handles
//! stay associated with this short-lived QA process until it exits.
use anyhow::{Result, ensure};
use std::{
    cell::Cell,
    ptr::{null, null_mut},
};
use windows::Win32::{
    Foundation::{HGLOBAL, HWND},
    System::{DataExchange::*, Memory::*},
};
use windows_sys::Win32::{
    Foundation::GENERIC_ALL,
    System::{StationsAndDesktops::*, Threading::GetCurrentThreadId},
    UI::WindowsAndMessaging::{CWF_CREATE_ONLY, WSF_VISIBLE},
};

thread_local! {
    static OWN: Cell<Option<(HWINSTA, HDESK)>> = const { Cell::new(None) };
    static DESKTOP: Cell<Option<HDESK>> = const { Cell::new(None) };
}

fn desktop_name(handle: HDESK) -> Option<Vec<u16>> {
    let mut buf = [0u16; 256];
    let mut n = 0;
    if handle.is_null()
        || unsafe {
            GetUserObjectInformationW(handle, UOI_NAME, buf.as_mut_ptr().cast(), 512, &mut n)
        } == 0
    {
        return None;
    }
    Some(buf.get(..(n as usize / 2))?.to_vec())
}

// For a standard user a named window station may be unavailable. A separate
// off-input desktop on WinSta0 can still test window styles and WM_CLOSE.
// This mode must never touch the station-wide clipboard or activate a window.
pub fn desktop(case: &str) -> Result<()> {
    let name: Vec<u16> = format!("SearchAgent-{case}")
        .encode_utf16()
        .chain([0])
        .collect();
    unsafe {
        let desk = CreateDesktopW(name.as_ptr(), null(), null(), 0, GENERIC_ALL, null());
        ensure!(
            !desk.is_null(),
            "创建测试桌面失败 {}",
            std::io::Error::last_os_error()
        );
        ensure!(desktop_name(desk).as_ref() == Some(&name), "非预期测试桌面");
        ensure!(
            SetThreadDesktop(desk) != 0,
            "切换测试线程桌面失败 {}",
            std::io::Error::last_os_error()
        );
        DESKTOP.set(Some(desk));
        ensure!(off_input(), "桌面隔离未成功");
    }
    Ok(())
}
pub fn off_input() -> bool {
    DESKTOP.get().is_some_and(|desk| unsafe {
        if desk != GetThreadDesktop(GetCurrentThreadId()) {
            return false;
        }
        let input = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if input.is_null() {
            return false;
        }
        let ok = desktop_name(desk)
            .zip(desktop_name(input))
            .is_some_and(|(a, b)| a != b);
        CloseDesktop(input);
        ok
    })
}

fn invisible(station: HWINSTA) -> bool {
    unsafe {
        let mut flags: USEROBJECTFLAGS = std::mem::zeroed();
        !station.is_null()
            && GetUserObjectInformationW(
                station,
                UOI_FLAGS,
                (&mut flags as *mut USEROBJECTFLAGS).cast(),
                std::mem::size_of_val(&flags) as u32,
                null_mut(),
            ) != 0
            && flags.dwFlags & WSF_VISIBLE as u32 == 0
    }
}

pub fn start(case: &str) -> Result<()> {
    let name: Vec<u16> = format!("SearchAgent-{}-{case}", std::process::id())
        .encode_utf16()
        .chain([0])
        .collect();
    let desktop: Vec<u16> = "Default".encode_utf16().chain([0]).collect();
    unsafe {
        let original = GetProcessWindowStation();
        let station = CreateWindowStationW(name.as_ptr(), CWF_CREATE_ONLY, GENERIC_ALL, null());
        ensure!(
            !station.is_null(),
            "创建独立窗口站失败 {}",
            std::io::Error::last_os_error()
        );
        ensure!(
            station != original && invisible(station),
            "窗口站必须独立且不可交互"
        );
        ensure!(
            SetProcessWindowStation(station) != 0,
            "连接独立窗口站失败 {}",
            std::io::Error::last_os_error()
        );
        let desk = CreateDesktopW(desktop.as_ptr(), null(), null(), 0, GENERIC_ALL, null());
        ensure!(
            !desk.is_null(),
            "创建独立桌面失败 {}",
            std::io::Error::last_os_error()
        );
        ensure!(
            SetThreadDesktop(desk) != 0,
            "连接独立桌面失败 {}",
            std::io::Error::last_os_error()
        );
        OWN.set(Some((station, desk)));
        ensure!(active(), "无法验证独立桌面，退出");
    }
    Ok(())
}

pub fn active() -> bool {
    OWN.get().is_some_and(|(station, desk)| unsafe {
        station == GetProcessWindowStation()
            && desk == GetThreadDesktop(GetCurrentThreadId())
            && invisible(station)
    })
}

/// Read only data written by this HWND, on the station just created by this
/// process. No host clipboard fallback. Return only the comparison result.
pub fn round_trip(hwnd: HWND, value: &str) -> Result<()> {
    ensure!(active(), "未连接独立窗口站");
    crate::platform::copy(hwnd, value)?;
    ensure!(active(), "窗口站已更换");
    let expected: Vec<u16> = value.encode_utf16().chain([0]).collect();
    unsafe {
        OpenClipboard(Some(hwnd))?;
        let result = (|| -> Result<()> {
            ensure!(GetClipboardOwner()? == hwnd, "剪贴板归属不符");
            let h = HGLOBAL(GetClipboardData(13)?.0);
            ensure!(GlobalSize(h) >= expected.len() * 2, "剪贴板文本不完整");
            let data = GlobalLock(h).cast::<u16>();
            ensure!(!data.is_null(), "剪贴板文本不可读");
            let equal = std::slice::from_raw_parts(data, expected.len()) == expected;
            let _ = GlobalUnlock(h);
            ensure!(equal, "复制文本不一致");
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}
