#![cfg(windows)]

//! Exercise the same download, interception and print code as the desktop.
//! The only sites, cookies and profile belong to this hidden test.
#[path = "../desktop/files/session.rs"]
mod session;
#[path = "files/site.rs"]
mod site;
#[path = "../desktop/files/store.rs"]
mod store;
#[path = "../desktop/files/transfer.rs"]
mod transfer;
use anyhow::{Context, Result, ensure};
use search_agent::webview::*;
use session::LinkEvent;
use std::{cell::RefCell, fs, path::Path, rc::Rc, sync::mpsc, time::Duration};
use store::{Kind, Saved, Stage};
use transfer::{Downloads, Update};
use webview2_com::NewWindowRequestedEventHandler;
use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

#[test]
fn safe_names_no_overwrite_and_local_launch() -> Result<()> {
    let root = tempfile::tempdir()?;
    for (name, want) in [
        ("../CON.pdf", "_CON.pdf"),
        ("..\\CON.pdf", "_CON (1).pdf"),
        ("A:ux.pdf", "A_ux.pdf"),
        ("..\\Lpt¹ .pdf", "_Lpt¹ .pdf"),
        ("a\u{202e}b.pdf", "a_b.pdf"),
        ("file#1.pdf ", "file#1.pdf"),
    ] {
        let f = Stage::new(root.path(), name, true)?;
        fs::write(&f.path, b"%PDF-1.4\n%%EOF\n")?;
        let file = f.finish().unwrap();
        assert_eq!(file.path, root.path().join(want));
        let url = store::edge_target(&file.path).unwrap();
        assert!(url.fragment().is_none() && url.query().is_none());
        assert_eq!(url.to_file_path().unwrap(), file.path);
    }
    for input in [
        r"\\server\share\doc.pdf",
        "a.pdf",
        "file:///X:/bad.pdf",
        r"C:\evil.exe",
    ] {
        assert!(store::edge_target(Path::new(input)).is_none());
    }
    let f = Stage::new(root.path(), "bad.pdf", false)?;
    fs::write(&f.path, b"<html>login %PDF-")?;
    assert_eq!(f.finish().unwrap_err(), store::INVALID_PDF);
    let f = Stage::new(root.path(), "incomplete.pdf", true)?;
    fs::write(&f.path, b"%PDF-1.7\ntruncated")?;
    assert_eq!(f.finish().unwrap_err(), store::INVALID_PDF);
    let f = Stage::new(root.path(), "login.docx", false)?;
    fs::write(&f.path, b"<html>Login required</html>")?;
    assert_eq!(f.finish().unwrap_err(), store::INVALID_DOCUMENT);
    assert_eq!(fs::read_dir(root.path())?.count(), 6);
    Ok(())
}

#[test]
fn simultaneous_names_and_open_policy() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("report.xlsx"), "original")?;
    let mut writers = vec![];
    for i in 0..8 {
        let stage = Stage::new(dir.path(), "report.xlsx", false)?;
        fs::write(&stage.path, [80, 75, 3, 4, 20, 0, 0, 0, i])?;
        writers.push(std::thread::spawn(move || stage.finish().unwrap()));
    }
    let mut bytes = vec![];
    for task in writers {
        let file = task.join().unwrap();
        assert_eq!(file.kind, Kind::Document);
        let content = fs::read(file.path)?;
        assert_eq!(content[..8], [80, 75, 3, 4, 20, 0, 0, 0]);
        bytes.extend_from_slice(&content[8..]);
    }
    bytes.sort();
    assert_eq!(bytes, (0..8).collect::<Vec<_>>());
    assert_eq!(fs::read(dir.path().join("report.xlsx"))?, b"original");
    for (name, expected) in [
        ("slides.PPTX", Kind::Document),
        ("invoice.docx", Kind::Document),
        ("invoice.docx.exe", Kind::Other),
        ("link.url", Kind::Other),
        ("file.pdf.lnk", Kind::Other),
    ] {
        let stage = Stage::new(dir.path(), name, false)?;
        fs::write(&stage.path, b"PK\x03\x04content")?;
        assert_eq!(stage.finish().unwrap().kind, expected);
    }
    Ok(())
}

enum Event {
    Loading(Update),
    Link(LinkEvent),
}
type Tx = mpsc::Sender<Event>;
fn attach(v: &View, dir: &Path, tx: Tx) -> Result<()> {
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PERMISSION_STATE_DENY,
        PermissionRequestedEventHandler,
    };
    unsafe {
        v.web.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                if let Some(a) = args {
                    a.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                }
                Ok(())
            })),
            &mut 0,
        )?;
    }
    let snd = tx.clone();
    transfer::bind(v, dir, move |u| {
        let _ = snd.send(Event::Loading(u));
    })?;
    session::monitor(v, move |event| {
        let _ = tx.send(Event::Link(event));
    })
}

fn inspect_popup(v: &View) -> Result<bool> {
    let (tx, rx) = mpsc::channel();
    session::inspect_empty_popup(v, move |empty| {
        let _ = tx.send(empty);
    })?;
    pump_until(Duration::from_secs(4), || rx.try_recv().ok())
}
fn script(v: &View, js: &str) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    View::execute(&v.web, None, js, move |_| {
        let _ = tx.send(());
    })?;
    pump_until(Duration::from_secs(4), || rx.try_recv().ok())
}

// Test-only input delivered to the hidden controller, never the Windows desktop.
// Each user action gets its own click. Chromium's multiple-download policy stays on.
fn click(v: &View, ctrl: bool) -> Result<()> {
    mouse(v, ctrl, "left")
}
fn mouse(v: &View, ctrl: bool, button: &str) -> Result<()> {
    mouse_at(v, ctrl, button, 20)
}
fn mouse_at(v: &View, ctrl: bool, button: &str, x: i32) -> Result<()> {
    use windows::core::{HSTRING, w};
    for kind in ["mousePressed", "mouseReleased"] {
        let (tx, rx) = mpsc::channel();
        let args = serde_json::json!({"x":x,"y":20,"button":button,"type":kind,"clickCount":1,"modifiers":if ctrl{2}else{0}});
        unsafe {
            v.web.CallDevToolsProtocolMethod(
                w!("Input.dispatchMouseEvent"),
                &HSTRING::from(args.to_string()),
                &webview2_com::CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                    move |hr, _| {
                        let _ = tx.send(hr);
                        Ok(())
                    },
                )),
            )?;
        }
        pump_until(Duration::from_secs(4), || rx.try_recv().ok())??;
    }
    Ok(())
}

fn context_request(v: &View, from: String, to: String) -> Result<bool> {
    let (tx, rx) = mpsc::channel();
    session::request_context(v, from, to, move |ok| {
        let _ = tx.send(ok);
    });
    pump_until(Duration::from_secs(6), || rx.try_recv().ok())
}
fn request(v: &View, url: &str) -> Result<()> {
    session::request(v, &v.source(), url, |_| {})
}

fn next(rx: &mpsc::Receiver<Event>) -> Result<Event> {
    pump_until(Duration::from_secs(10), || rx.try_recv().ok())
}

fn completed(rx: &mpsc::Receiver<Event>, v: &View) -> Result<Saved, &'static str> {
    let mut jobs = Downloads::default();
    loop {
        match next(rx).expect("expected download event") {
            Event::Loading(u) => {
                if let Some(result) = jobs.apply(1, u) {
                    assert!(jobs.idle(), "attempt remained after terminal event");
                    jobs.shutdown();
                    return result;
                }
            }
            Event::Link(LinkEvent::Blob(url)) => request(v, &url).unwrap(),
            Event::Link(LinkEvent::Error(s)) => return Err(s),
            Event::Link(LinkEvent::Context(from, to)) => {
                panic!("unexpected click {} {}", from.len(), to.len())
            }
            Event::Link(LinkEvent::Document(_)) => {}
        }
    }
}

#[test]
fn isolated_login_popup_downloads_and_print() -> Result<()> {
    let _sta = Apartment::enter()?;
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("downloads");
    let site = site::Site::new()?;
    let hwnd = hidden_window()?;
    let mut pid = 0;
    {
        let env = environment(&dir.path().join("profile"))?;
        let page = View::open(&env, hwnd, Role::Page)?;
        page.bounds(
            windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: 800,
                bottom: 500,
            },
            true,
        )?;
        let children = Rc::new(RefCell::new(Vec::new()));
        let (tx, rx) = mpsc::channel();
        attach(&page, &root, tx.clone())?;
        let dir = root.clone();
        let popup = children.clone();
        unsafe {
            page.web.BrowserProcessId(&mut pid)?;
            page.web.add_NewWindowRequested(
                &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    args.SetHandled(true)?;
                    let done = args.GetDeferral()?;
                    let (tabs, dir, tx) = (popup.clone(), dir.clone(), tx.clone());
                    let _ = View::begin(&env, hwnd, Role::Page, move |result| {
                        if let Ok(v) = result
                            && attach(&v, &dir, tx).is_ok()
                        {
                            let _ = args.SetNewWindow(&v.web);
                            tabs.borrow_mut().push(v);
                        }
                        let _ = done.Complete();
                    });
                    Ok(())
                })),
                &mut 0,
            )?;
        }
        page.navigate(&format!("{}/page", site.base))?;
        pump_until(Duration::from_secs(8), || {
            (page.title() == "sample").then_some(())
        })
        .context("initial page")?;
        let (send, recv) = mpsc::channel();
        transfer::print(&page, &root, move |r| {
            let _ = send.send(r);
        })?;
        let export = pump_until(Duration::from_secs(9), || recv.try_recv().ok())?.unwrap();
        let pdf = fs::read(&export.path)?;
        ensure!(pdf.starts_with(b"%PDF-"));
        *site.pdf.lock().unwrap() = pdf.clone();
        println!("PASS page export");
        let check = |label: &str| -> Result<()> {
            println!("checking {label}");
            let saved = completed(&rx, &page).unwrap();
            assert_eq!(saved.kind, Kind::Pdf);
            ensure!(fs::read(&saved.path)? == pdf, "{label} PDF differs");
            println!("PASS {label}");
            Ok(())
        };
        request(&page, &format!("{}/doc?direct", site.base))?;
        check("direct Cookie + Referer")?;
        for (label, script_text) in [
            (
                "target blank",
                "{const a=document.createElement('a');a.href='/doc?blank';a.target='_blank';a.click()}",
            ),
            (
                "form POST",
                "{const f=document.createElement('form');f.method='post';f.action='/doc?post';f.target='_blank';f.innerHTML='<input name=ticket value=fixture>';document.body.append(f);f.submit()}",
            ),
            (
                "delayed navigation",
                "{const w=window.open();w.opener=null;setTimeout(()=>w.location.href='/doc?delay',100)}",
            ),
            ("302 redirect", "void window.open('/redirect')"),
        ] {
            script(&page, script_text)?;
            check(label)?;
        }
        script(
            &page,
            "document.body.innerHTML='<a style=\"display:block;padding:20px\" href=\"/doc?ctrl\">ctrl</a>'",
        )?;
        click(&page, true)?;
        check("Ctrl + click")?;
        let mut popups = std::mem::take(&mut *children.borrow_mut());
        ensure!(popups.len() == 5, "five expected download popups");
        for v in &popups {
            ensure!(inspect_popup(v)?, "expected untouched download popup")
        }
        let populated = popups.pop().unwrap();
        script(&populated, "document.body.textContent='Keep this popup'")?;
        ensure!(
            !inspect_popup(&populated)?,
            "never close populated blank popup"
        );
        ensure!(!inspect_popup(&page)?, "never close originating page");
        drop(popups);
        println!("PASS empty and populated popup checks");
        script(
            &page,
            "document.querySelector('a').href='/private';document.querySelector('a').rel='noreferrer'",
        )?;
        click(&page, true)?;
        pump_until(Duration::from_secs(4), || {
            children
                .borrow()
                .iter()
                .any(|v| v.title() == "private")
                .then_some(())
        })
        .context("Ctrl: noreferrer preserved")?;
        println!("PASS Ctrl + click noreferrer");
        // Select only the custom command. Suppress all native menu UI in this test.
        unsafe {
            use webview2_com::{
                ContextMenuRequestedEventHandler, Microsoft::Web::WebView2::Win32::ICoreWebView2_11,
            };
            use windows::core::Interface;
            page.web
                .cast::<ICoreWebView2_11>()?
                .add_ContextMenuRequested(
                    &ContextMenuRequestedEventHandler::create(Box::new(|_, a| {
                        if let Some(a) = a {
                            a.SetHandled(true)?;

                            let first = a.MenuItems()?.GetValueAtIndex(0)?;
                            if wide(|p| first.Label(p)) == "下载并打开文件（当前登录态）"
                            {
                                let mut command = 0;
                                first.CommandId(&mut command)?;
                                a.SetSelectedCommandId(command)?;
                            }
                        }
                        Ok(())
                    })),
                    &mut 0,
                )?;
        }
        script(
            &page,
            "document.querySelector('a').href='/doc?context';document.querySelector('a').rel=''",
        )?;
        mouse(&page, false, "right")?;
        loop {
            match next(&rx)? {
                Event::Link(LinkEvent::Document(_)) => continue,
                Event::Link(LinkEvent::Context(from, to)) => {
                    assert_eq!(from, page.source());
                    assert!(to.ends_with("/doc?context"));
                    ensure!(
                        context_request(&page, from, to)?,
                        "top-level context probe failed"
                    );
                    break;
                }
                _ => anyhow::bail!("Unexpected context event"),
            }
        }
        check("right click menu")?;
        let other = site::Site::new()?;
        *other.pdf.lock().unwrap() = pdf.clone();
        // Both frames have identical URLs but only one got the native event.
        // Top-level script rejects any attempt to create a download link here.
        script(
            &page,
            &format!(
                r#"
          window.originalCreate=document.createElement;
          document.body.innerHTML='<iframe style="position:fixed;border:0;inset:0" src="{0}/frame"></iframe><iframe style="position:fixed;left:350px" src="{0}/frame"></iframe>';
          document.createElement=function(tag){{if(tag==='a'){{document.title='wrong-frame';throw Error('wrong target')}}return originalCreate.call(document,tag)}};
          let count=0;
          for (const f of document.querySelectorAll('iframe')) f.onload=()=>{{if(++count===2)document.title='frames-ready'}};
        "#,
                other.base
            ),
        )?;
        pump_until(Duration::from_secs(5), || {
            (page.title() == "frames-ready" && page.frames().len() == 2).then_some(())
        })
        .context("two equal frames")?;
        let frame_hit = |x| -> Result<(String, String)> {
            mouse_at(&page, false, "right", x)?;
            loop {
                match next(&rx)? {
                    Event::Link(LinkEvent::Document(_)) => continue,
                    Event::Link(LinkEvent::Context(from, to)) => return Ok((from, to)),
                    _ => anyhow::bail!("Unexpected frame event"),
                }
            }
        };
        let (from, to) = frame_hit(20)?;
        ensure!(from == format!("{}/frame", other.base), "wrong frame URI");
        ensure!(
            to == format!("{}/doc?inside", other.base),
            "wrong native hit"
        );
        ensure!(
            context_request(&page, from.clone(), to.clone())?,
            "frame context probe failed"
        );
        check("right click cross-origin iframe")?;
        assert_eq!(page.title(), "frames-ready");
        ensure!(
            !context_request(&page, from, to)?,
            "native hit must be single use"
        );
        assert_eq!(
            other
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|p| *p == "/doc?inside")
                .count(),
            1
        );
        let ignored = frame_hit(20)?;
        let (from, to) = frame_hit(385)?;
        assert!(ignored.0 == from && ignored.1 == to);
        ensure!(
            !context_request(&page, from.clone(), to.clone())?,
            "ambiguous native targets"
        );
        for frame in page.frames() {
            let (tx, rx) = mpsc::channel();
            View::execute(
                &page.web,
                Some(&frame),
                "document.querySelector('a').href='/changed'",
                move |_| {
                    let _ = tx.send(());
                },
            )?;
            pump_until(Duration::from_secs(3), || rx.try_recv().ok())?;
        }
        ensure!(
            !context_request(&page, from, to)?,
            "changed link must not be clicked"
        );
        assert_eq!(
            other
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|p| *p == "/doc?inside" || *p == "/changed")
                .count(),
            1
        );
        println!("PASS ambiguous, changed and previously consumed iframe targets rejected");
        script(&page, "document.createElement=window.originalCreate")?;
        script(&page, "document.body.textContent='test'")?;
        script(
            &page,
            "fetch('/doc?xhr').then(async r=>{window.blob=URL.createObjectURL(await r.blob());document.title=r.headers.get('Content-Disposition')})",
        )?;
        let current = loop {
            if let Event::Link(LinkEvent::Document(url)) = next(&rx)?
                && url.ends_with("/doc?xhr")
            {
                break url;
            }
        };
        pump_until(Duration::from_secs(5), || {
            (page.title() == "inline; filename=\"fixture.pdf\"").then_some(())
        })
        .context("PDF.js inline")?;
        println!("PASS unmodified fetch and current PDF");
        click(&page, false)?;
        request(&page, &current)?;
        check("current PDF explicit download")?;
        click(&page, false)?;
        script(
            &page,
            "{const a=document.createElement('a');a.href=window.blob;a.download='blob.pdf';a.click()}",
        )?;
        check("Blob download")?;
        click(&page, false)?;
        script(&page, "void window.open(window.blob)")?;
        check("Blob popup")?;
        for (title, link) in [
            ("HTML", "'/html'"),
            (
                "Blob HTML",
                "URL.createObjectURL(new Blob(['<title>Blob HTML</title>'],{type:'text/html'}))",
            ),
        ] {
            script(&page, &format!("void window.open({link})"))?;
            pump_until(Duration::from_secs(8), || {
                children
                    .borrow()
                    .iter()
                    .any(|v| v.title() == title)
                    .then_some(())
            })
            .context(title)?;
            println!("PASS {title}");
        }
        click(&page, false)?;
        request(&page, &format!("{}/office", site.base))?;
        assert_eq!(completed(&rx, &page).unwrap().kind, Kind::Document);
        println!("PASS Office");
        for (path, want) in [
            ("/fake.pdf", "不是有效 PDF"),
            ("/login", "不是有效 PDF"),
            ("/bad-mime", "不是有效 PDF"),
            ("/broken.pdf", "文件下载失败"),
            ("/denied.pdf", "文件下载失败"),
        ] {
            click(&page, false)?;
            request(&page, &format!("{}{path}", site.base))?;
            let err = completed(&rx, &page).unwrap_err();
            ensure!(err.contains(want), "{path} got {err}");
            println!("PASS {path}");
        }
        click(&page, false)?;
        request(&page, &format!("{}/pause.pdf", site.base))?;
        let mut jobs = Downloads::default();
        loop {
            match next(&rx)? {
                Event::Loading(u @ Update::Start(..)) => {
                    jobs.apply(1, u);
                    break;
                }
                Event::Link(LinkEvent::Document(_)) => continue,
                _ => anyhow::bail!("Expected a live transfer"),
            }
        }
        assert!(jobs.busy(1) && !jobs.busy(2));
        jobs.cancel_tab(2);
        assert!(jobs.busy(1));
        jobs.shutdown();
        assert!(jobs.idle());
        println!("PASS shutdown with active download");
        let requests = site.requests.lock().unwrap();
        for path in [
            "/doc?direct",
            "/doc?blank",
            "/doc?post",
            "/doc?ctrl",
            "/doc?context",
            "/doc?delay",
            "/doc?redirect",
        ] {
            assert_eq!(requests.iter().filter(|s| *s == path).count(), 1);
        }
        assert_eq!(requests.iter().filter(|p| *p == "/doc?xhr").count(), 2);
        assert_eq!(fs::read_dir(&root)?.count(), 13);
    }
    unsafe {
        DestroyWindow(hwnd)?;
    }
    wait_browser_exit(pid);
    Ok(())
}
#[test]
fn blob_same_tab() -> Result<()> {
    let _sta = Apartment::enter()?;
    let temp = tempfile::tempdir()?;
    let site = site::Site::new()?;
    let hwnd = hidden_window()?;
    let mut pid = 0;
    {
        let env = environment(&temp.path().join("profile"))?;
        let page = View::open(&env, hwnd, Role::Page)?;
        unsafe {
            page.web.BrowserProcessId(&mut pid)?;
        }
        let (tx, rx) = mpsc::channel();
        page.bounds(
            windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: 800,
                bottom: 500,
            },
            true,
        )?;
        attach(&page, &temp.path().join("downloads"), tx)?;
        page.navigate(&format!("{}/page", site.base))?;
        pump_until(Duration::from_secs(8), || {
            (page.title() == "sample").then_some(())
        })?;
        let (tx, print) = mpsc::channel();
        transfer::print(&page, temp.path(), move |r| {
            let _ = tx.send(r);
        })?;
        let export = pump_until(Duration::from_secs(8), || print.try_recv().ok())?.unwrap();
        let pdf = fs::read(export.path)?;
        *site.pdf.lock().unwrap() = pdf.clone();
        script(
            &page,
            "fetch('/doc?blob').then(r=>r.blob()).then(b=>location.href=window.ownBlob=URL.createObjectURL(b))",
        )?;
        let saved = completed(&rx, &page).unwrap();
        ensure!(saved.kind == Kind::Pdf && fs::read(saved.path)? == pdf);
        ensure!(
            page.source() == format!("{}/page", site.base),
            "must keep creator document"
        );
        println!("PASS same-tab Blob PDF");
        script(
            &page,
            "document.body.innerHTML='<a style=\"display:block;padding:20px\">Open</a>';document.querySelector('a').href=window.ownBlob",
        )?;
        mouse(&page, false, "left")?;
        let clicked = completed(&rx, &page).unwrap();
        ensure!(clicked.kind == Kind::Pdf && fs::read(clicked.path)? == pdf);
        ensure!(page.source() == format!("{}/page", site.base));
        println!("PASS same-tab click Blob PDF");
        script(
            &page,
            "location.href=URL.createObjectURL(new Blob(['<title>same tab HTML</title>'],{type:'text/html'}))",
        )?;
        pump_until(Duration::from_secs(4), || {
            (page.title() == "same tab HTML").then_some(())
        })
        .context("same-tab HTML")?;
        println!("PASS same-tab Blob HTML");
    }
    unsafe {
        DestroyWindow(hwnd)?;
    }
    wait_browser_exit(pid);
    Ok(())
}
