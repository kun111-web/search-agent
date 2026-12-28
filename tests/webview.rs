#![cfg(windows)]

//! Real Evergreen controllers, synthetic loopback documents, no desktop interaction.
use anyhow::{Context, Result};
use search_agent::webview::*;
use serde_json::Value;
use std::{
    cell::RefCell,
    io::{Read, Write},
    net::TcpListener,
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    Win32::{Foundation::RECT, UI::WindowsAndMessaging::*},
    core::{HSTRING, Interface},
};

#[test]
fn setup_smoke() -> Result<()> {
    smoke()
}

fn evaluate(v: &View, frame: Option<&ICoreWebView2Frame2>, js: &str) -> Result<Value> {
    let (send, recv) = mpsc::channel();
    View::execute(&v.web, frame, js, move |value| {
        let _ = send.send(value);
    })?;
    pump_until(Duration::from_secs(8), || recv.try_recv().ok())
}

fn fixture() -> Result<String> {
    let socket = TcpListener::bind("127.0.0.1:0")?;
    let root = format!("http://{}", socket.local_addr()?);
    std::thread::spawn(move || {
        for mut c in socket.incoming().flatten() {
            std::thread::spawn(move || {
                let mut buf = [0; 8192];
                let Ok(bytes) = c.read(&mut buf) else { return };
                let request = String::from_utf8_lossy(&buf[..bytes]);
                let mut headers = "Content-Type: text/html; charset=UTF-8";
                let body = match request.split_whitespace().nth(1) {
                    Some("/a") => {
                        headers = "Content-Type: text/html\r\nSet-Cookie: fixture=OK; Path=/; Max-Age=86400";
                        "<title>one</title><script>localStorage.setItem('shared','yes');window.n=0;setInterval(()=>document.body.dataset.n=++n,100)</script><iframe src='/child'></iframe>"
                    }
                    Some("/b") => {
                        "<title>two</title><script>window.n=0;setInterval(()=>document.body.dataset.n=++n,120)</script>"
                    }
                    Some("/child") => {
                        "<title>child</title><p>inside frame</p><iframe src='/nested'></iframe>"
                    }
                    Some("/nested") => "<title>nested</title>nested-frame",
                    Some("/popup") => "<title>popup</title><p>target blank</p>",
                    Some("/file") => {
                        headers = "Content-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"test.txt\"";
                        "fixture download"
                    }
                    _ => "",
                };
                let _ = write!(
                    c,
                    "HTTP/1.1 200 OK\r\n{headers}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    Ok(root)
}

fn until(test: impl Fn() -> bool) -> Result<()> {
    pump_until(Duration::from_secs(12), || test().then_some(()))
}

#[test]
fn shared_profile_background_frames_popups_downloads_and_orb() -> Result<()> {
    let _sta = Apartment::enter()?;
    let dir = tempfile::tempdir()?;
    let root = fixture()?;
    let hwnd = hidden_window()?;
    let orb = hidden_window()?;
    let pid;
    {
        let env = environment(&dir.path().join("browser"))?;
        let one = View::open(&env, hwnd, Role::Page)?;
        let two = View::open(&env, hwnd, Role::Page)?;
        let panel = View::open(&env, orb, Role::Orb)?;
        let bounds = RECT {
            left: 0,
            top: 0,
            right: 880,
            bottom: 640,
        };
        one.bounds(bounds, true)?;
        two.bounds(bounds, false)?;
        panel.bounds(
            RECT {
                right: 256,
                bottom: 180,
                ..Default::default()
            },
            true,
        )?;
        panel.show_html("<title>panel</title>")?;
        let mut first = 0;
        let mut second = 0;
        unsafe {
            one.web.BrowserProcessId(&mut first)?;
            two.web.BrowserProcessId(&mut second)?;
            assert_eq!(first, second);
            assert_ne!(first, 0);
            assert!(!flag(|p| one.web.Settings()?.IsWebMessageEnabled(p)));
            assert!(flag(|p| panel.web.Settings()?.IsWebMessageEnabled(p)));
        }
        pid = first;
        one.navigate(&format!("{root}/a"))?;
        until(|| one.frames().len() >= 2 && panel.title() == "panel")
            .context("nested frame or orb")?;
        two.navigate(&format!("{root}/b"))?;
        until(|| two.title() == "two")?;
        assert_eq!(
            evaluate(
                &two,
                None,
                "[document.cookie,localStorage.getItem('shared'),typeof window.browser,typeof window.orb]"
            )?,
            serde_json::json!(["fixture=OK", "yes", "undefined", "undefined"])
        );
        one.bounds(bounds, false)?;
        two.bounds(bounds, true)?;
        let start = Instant::now();
        until(|| start.elapsed() >= Duration::from_millis(1400))?;
        for v in [&one, &two] {
            let count = evaluate(v, None, "Number(document.body.dataset.n)")?;
            assert!(
                count.as_u64().unwrap_or(0) >= 2,
                "timer did not advance: {count}"
            );
        }
        let mut titles = Vec::new();
        for frame in one.frames() {
            titles.push(evaluate(&one, Some(&frame), "document.title")?);
        }
        assert!(titles.contains(&Value::from("child")) && titles.contains(&Value::from("nested")));
        let pop = Rc::new(RefCell::new(None::<View>));
        let store = pop.clone();
        let e = env.clone();
        let file = dir.path().join("download.txt");
        let dest = file.clone();
        unsafe {
            two.web.add_NewWindowRequested(
                &NewWindowRequestedEventHandler::create(Box::new(move |_, a| {
                    if let Some(a) = a {
                        let done = a.GetDeferral()?;
                        let store = store.clone();
                        a.SetHandled(true)?;
                        View::begin(&e, hwnd, Role::Page, move |v| {
                            if let Ok(v) = v {
                                let _ = a.SetNewWindow(&v.web);
                                *store.borrow_mut() = Some(v);
                            }
                            let _ = done.Complete();
                        })
                        .map_err(|_| windows::core::Error::from_thread())?;
                    }
                    Ok(())
                })),
                &mut 0,
            )?;
            two.web.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
                &DownloadStartingEventHandler::create(Box::new(move |_, a| {
                    if let Some(a) = a {
                        a.SetResultFilePath(&HSTRING::from(dest.as_os_str()))?;
                        a.SetHandled(true)?;
                    }
                    Ok(())
                })),
                &mut 0,
            )?;
        }
        evaluate(&two, None, "void window.open('/popup','_blank')")?;
        until(|| pop.borrow().as_ref().is_some_and(|v| v.title() == "popup"))
            .context("target blank")?;
        evaluate(
            &two,
            None,
            "{const a=document.createElement('a');a.download='test.txt';a.href='/file';a.click()}",
        )?;
        until(|| std::fs::read(&file).is_ok_and(|data| data == b"fixture download"))
            .context("download")?;
        evaluate(&one, None, "document.querySelector('iframe').remove()")?;
        until(|| one.frames().is_empty()).context("destroy frame")?;
        println!(
            "shared browser + persistent session values + hidden timers + nested frame lifecycle + popup + file + second transparent controller verified"
        );
    }
    unsafe {
        DestroyWindow(orb)?;
        DestroyWindow(hwnd)?;
    }
    wait_browser_exit(pid);
    Ok(())
}
