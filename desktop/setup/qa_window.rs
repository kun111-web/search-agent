/// The child is a local test binary, not Electron. Its hidden HWND lets us
/// observe WM_CLOSE without touching existing accounts, sites, or profiles.
pub fn window_fixture(dir: &std::path::Path) {
    use std::ptr::{null, null_mut};
    use std::{
        fs, thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    unsafe {
        let window = CreateWindowExW(
            WS_EX_NOACTIVATE,
            class.as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            4,
            4,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        assert!(!window.is_null());
        fs::write(dir.join("ready"), b"ready").unwrap();
        let start = Instant::now();
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_CLOSE && msg.hwnd == window {
                    fs::write(dir.join("received"), b"WM_CLOSE").unwrap();
                    DestroyWindow(window);
                    return;
                }
                DispatchMessageW(&msg);
            }
            if dir.join("done").exists() {
                DestroyWindow(window);
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(90));
            thread::sleep(Duration::from_millis(20));
        }
    }
}
