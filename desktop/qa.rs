//! Hidden integration-test driver. Not compiled into the installer or production app.
//! Only stdin is accepted, and every profile lives below a private test directory.
pub mod station;
use crate::{app::App, platform};
use anyhow::{Context, Result, ensure};
use search_agent::webview::{View, flag};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{self, BufRead, Write},
    path::PathBuf,
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, CapturePreviewCompletedHandler,
    Microsoft::Web::WebView2::Win32::*,
};
use windows::{
    Win32::{
        Foundation::*,
        System::Com::{STGM_CREATE, STGM_SHARE_EXCLUSIVE, STGM_WRITE},
        UI::{Shell::SHCreateStreamOnFileEx, WindowsAndMessaging::*},
    },
    core::{HSTRING, Interface},
};

fn component(name: &str) -> Result<&str> {
    ensure!(
        !name.is_empty()
            && name.len() <= 96
            && name
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'-' | b'_')),
        "无效用例名"
    );
    Ok(name)
}
pub fn root(name: &str) -> Result<PathBuf> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(r"out\qa-rust\cases")
        .join(component(name)?);
    std::fs::create_dir_all(&path)?;
    Ok(path)
}

#[derive(Default)]
pub struct QA {
    pub confirm: bool,
    pub export: Option<PathBuf>,
    pub copied: String,
    pub native_copies: u32,
    pub edge_open: Option<(PathBuf, String)>,
    pub cursor: Option<POINT>,
    trace_disabled: bool,
    events: VecDeque<Value>,
    notices: VecDeque<Value>,
}
impl QA {
    pub fn event(&mut self, event: &Value) {
        if self.trace_disabled {
            return;
        }
        if self.events.len() >= 1000 {
            self.events.pop_front();
        }
        self.events.push_back(event.clone());
    }
    pub fn notice(&mut self, event: &Value) {
        if self.notices.len() >= 256 {
            self.notices.pop_front();
        }
        self.notices.push_back(event.clone());
    }
}

fn output(value: Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

pub fn connect(app: &mut App) {
    let proxy = app.proxy.clone();
    let mut pid = 0;
    unsafe {
        let _ = app.toolbar.web.BrowserProcessId(&mut pid);
    }
    output(
        json!({"ready":true,"version":search_agent::VERSION,"pid":std::process::id(),"webPid":pid,
            "profileName":search_agent::PROFILE_NAME}),
    );
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let id = v["id"].as_u64().unwrap_or_default();
            proxy.post(move |a| match a.command(id, &v) {
                Ok(Some(result)) => output(json!({"id":id,"result":result})),
                Ok(None) => {}
                Err(e) => output(json!({"id":id,"error":e.to_string()})),
            });
        }
        proxy.post(App::quit);
    });
}

fn layout(view: &View) -> Value {
    unsafe {
        let mut target = COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL::default();
        let low = view
            .web
            .cast::<ICoreWebView2_19>()
            .and_then(|v| v.MemoryUsageTargetLevel(&mut target))
            .ok()
            .map(|_| target == COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
        let mut r = RECT::default();
        let _ = view.control.Bounds(&mut r);
        let mut zoom = 0.;
        let _ = view.control.ZoomFactor(&mut zoom);
        json!({"x":r.left,"y":r.top,"w":r.right-r.left,"h":r.bottom-r.top,"shown":flag(|p|view.control.IsVisible(p)),
          "lowMemoryTarget":low,"zoom":zoom,"frames":view.frames().len()})
    }
}
impl App {
    fn target(&self, who: &str) -> Result<&View> {
        match who {
            "toolbar" => Some(&self.toolbar),
            "collector" => Some(&self.collector),
            "orb" => self.orb.view.as_ref(),
            "page" => self.browser.current(),
            id => self
                .browser
                .get(id.parse().unwrap_or(0))
                .and_then(|t| t.page()),
        }
        .context("控制器未就绪")
    }
    fn command(&mut self, id: u64, cmd: &Value) -> Result<Option<Value>> {
        let target = cmd["target"].as_str().unwrap_or("page");
        match cmd["cmd"].as_str().unwrap_or("") {
            "info" => {
                let mut data = self.state();
                data["privateStation"] = json!(station::active());
                data["offInput"] = json!(station::off_input());
                data["nativeCopies"] = json!(self.qa.native_copies);
                data["edgeOpen"] = json!(self.qa.edge_open);
                data["mainShown"] = json!(unsafe { IsWindowVisible(self.hwnd()).as_bool() });
                data["floatShown"] = json!(unsafe { IsWindowVisible(self.float.0).as_bool() });
                let g = self.orb.geometry;
                let rect = g.bounds;
                let style = unsafe { GetWindowLongPtrW(self.float.0, GWL_EXSTYLE) } as u32;
                data["orb"] = json!({"visible":self.orb.visible,"expanded":self.orb.expanded,
                    "ball":[g.ball.x,g.ball.y],"bounds":[rect.left,rect.top,rect.right,rect.bottom],"dpi":g.dpi,
                    "left":g.left,"transparent":style&WS_EX_TRANSPARENT.0!=0,"top":style&WS_EX_TOPMOST.0!=0,
                    "noActivate":style&WS_EX_NOACTIVATE.0!=0,"prefs":self.orb.preferences()});
                data["visible"] = json!(unsafe {
                    IsWindowVisible(self.hwnd()).as_bool()
                        || IsWindowVisible(self.float.0).as_bool()
                });
                data["location"] = json!(
                    self.browser.current().map(|v| v
                        .source()
                        .chars()
                        .take(120)
                        .collect::<String>())
                );
                data["layout"] = json!({"page":self.browser.current().map(layout),"collector":layout(&self.collector),
                  "toolbar":layout(&self.toolbar),"orb":self.orb.view.as_ref().map(layout)});
                data["copied"] = json!(self.qa.copied);
                for (i, t) in self.browser.tabs.iter().enumerate() {
                    data["tabs"][i]["layout"] = json!(t.page().map(layout));
                    data["tabs"][i]["ready"] = json!(t.ready);
                    data["tabs"][i]["recoveries"] = json!(t.crash_count);
                    data["tabs"][i]["doc"] = json!(t.document.is_some());
                }
                return Ok(Some(data));
            }
            "eval" => {
                let script = cmd["js"].as_str().context("需要脚本")?;
                self.target(target)?
                    .eval(script, move |v| output(json!({"id":id,"result":v})))?;
                return Ok(None);
            }
            "crash-renderer" => {
                // Only the isolated build can target a renderer in its own UDF.
                unsafe {
                    self.target(target)?.web.CallDevToolsProtocolMethod(
                        &HSTRING::from("Page.crash"),
                        &HSTRING::from("{}"),
                        &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                            |_, _| Ok(()),
                        )),
                    )?;
                }
            }
            "mouse" => {
                let kind = cmd["event"].as_str().context("缺少鼠标事件")?;
                ensure!(
                    matches!(kind, "mouseMoved" | "mousePressed" | "mouseReleased"),
                    "无效指针事件"
                );
                let params = json!({"type":kind,"x":cmd["x"],"y":cmd["y"],"button":"left","clickCount":1,"modifiers":cmd["modifiers"].as_i64().unwrap_or(0)});
                unsafe {
                    self.target(target)?.web.CallDevToolsProtocolMethod(
                        &HSTRING::from("Input.dispatchMouseEvent"),
                        &HSTRING::from(params.to_string()),
                        &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                            move |hr, _| {
                                if let Err(e) = hr {
                                    output(json!({"id":id,"error":e.to_string()}));
                                } else {
                                    output(json!({"id":id,"result":true}));
                                }
                                Ok(())
                            },
                        )),
                    )?;
                }
                return Ok(None);
            }
            "shot" => {
                let name = component(cmd["name"].as_str().context("需要截图名")?)?;
                let path = self
                    .store
                    .root()
                    .parent()
                    .and_then(|p| p.parent())
                    .context("未就绪")?
                    .join(format!("{name}.png"));
                unsafe {
                    let stream = SHCreateStreamOnFileEx(
                        &HSTRING::from(path.as_os_str()),
                        (STGM_CREATE | STGM_WRITE | STGM_SHARE_EXCLUSIVE).0,
                        0,
                        true,
                        None,
                    )?;
                    let copy = stream.clone();
                    self.target(target)?.web.CapturePreview(
                        COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                        &stream,
                        &CapturePreviewCompletedHandler::create(Box::new(move |hr| {
                            drop(copy);
                            if let Err(e) = hr {
                                output(json!({"id":id,"error":e.to_string()}));
                            } else {
                                output(json!({"id":id,"result":path}));
                            }
                            Ok(())
                        })),
                    )?;
                }
                return Ok(None);
            }
            "disable-trace" => {
                self.qa.trace_disabled = true;
                self.qa.events.clear();
            }
            "events" => {
                return Ok(Some(
                    json!({"events":std::mem::take(&mut self.qa.events),"files":std::mem::take(&mut self.qa.notices)}),
                ));
            }
            "confirm" => self.qa.confirm = cmd["yes"] == true,
            "export" => {
                let ext = cmd["ext"].as_str().unwrap_or_default();
                ensure!(matches!(ext, "md" | "csv" | "json"), "格式不正确");
                std::fs::create_dir_all(&self.downloads)?;
                self.qa.export = Some(self.downloads.join(format!(
                    "{}.{}",
                    component(cmd["name"].as_str().unwrap_or("archive"))?,
                    ext
                )));
            }
            "file" => self.file_action(cmd["action"].as_u64().unwrap_or(0) as usize)?,
            "link" => self.download_link(
                self.browser.active,
                cmd["url"].as_str().context("缺少链接")?,
            )?,
            "cursor" => {
                self.qa.cursor = Some(POINT {
                    x: cmd["x"].as_i64().context("坐标")? as i32,
                    y: cmd["y"].as_i64().context("坐标")? as i32,
                });
                self.orb_tick();
            }
            "key" => {
                let name = platform::shortcut(
                    cmd["key"].as_u64().context("缺少按键")? as u32,
                    cmd["ctrl"] == true,
                    cmd["shift"] == true,
                    cmd["alt"] == true,
                )
                .context("未知快捷键")?;
                ensure!(name != "page:devtools", "隔离测试禁止可见工具窗口");
                self.shortcut(name);
            }
            "close-window" => {
                ensure!(station::off_input() || station::active(), "只允许独立桌面");
                let hwnd = if target == "orb" {
                    self.float.0
                } else {
                    self.hwnd()
                };
                unsafe {
                    PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))?;
                }
            }
            "quit" => self.quit(),
            _ => anyhow::bail!("未知测试命令"),
        }
        Ok(Some(json!(true)))
    }
}
