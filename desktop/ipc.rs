//! The only dispatch table for requests from the three trusted panels.
//! Blocking file operations are FIFO, so an older preference cannot overwrite a restore.
use crate::{
    app::{App, Proxy},
    platform,
    ui::{self, Call},
};
use anyhow::{Context, Result, ensure};
use search_agent::{engine::Engine, storage::Store, webview::Role};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::mpsc, thread};
use tokio::runtime::Handle;

type Answer = Result<Value, String>;
type ApplyImport = Box<dyn FnOnce(&Store) -> Answer + Send>;

pub enum Op {
    Persist(Value, Value),
    Request(Call, String, Value, Option<PathBuf>),
    ApplyImport(Call, ApplyImport),
    Quit,
}

fn work(
    store: &Store,
    engine: &Engine,
    rt: &Handle,
    cmd: &str,
    args: Value,
    path: Option<PathBuf>,
) -> Answer {
    let arg = args[0].as_str().unwrap_or_default();
    let request = |name: &str| rt.block_on(engine.request(name, json!([]), None));
    match cmd {
        "settings:get" => store.public_settings(),
        "settings:save" => store.save_settings(&args[0]),
        "archive:days" => store.list_days(),
        "archive:day" => store.read_day_page(
            arg,
            args[1].as_u64().unwrap_or(0) as usize,
            args[2].as_u64().unwrap_or(50).clamp(1, 200) as usize,
        ),
        "archive:remove-item" => store.remove_item(arg, args[1].as_str().ok_or("没有指定记录")?),
        "archive:remove-day" => store.remove_day(arg),
        "archive:export" => store.export(args[0].as_str(), path.as_ref().ok_or("请选择导出文件")?),
        "archive:clear" => request("engine:clear"),
        "data:status" => store.status(),
        "data:backup" => {
            request("engine:flush")?;
            store.backup()
        }
        "data:report" => store.report(),
        "data:ack" => store.acknowledge(arg),
        "data:restore" => {
            store.verify(arg)?;
            request("engine:flush")?;
            request("engine:reset")?;
            // The engine is already stopped and clean. A successful restore must
            // restart before any old panel can write back its in-memory preferences.
            let result = store.restore(arg);
            if result.is_err() {
                let _ = request("engine:reset");
            }
            result
        }
        "agent:state" | "cache:stats" | "cache:clear" | "collect:start" | "collect:stop"
        | "filter:start" | "filter:stop" => rt.block_on(engine.request(cmd, args, None)),
        _ => Err("无效操作".into()),
    }
}

pub fn start_worker(
    store: Store,
    engine: Engine,
    proxy: Proxy,
) -> (mpsc::Sender<Op>, thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let rt = Handle::current();
    let worker = thread::spawn(move || {
        let mut error = None;
        for op in rx {
            match op {
                Op::Persist(session, panel) => {
                    error = store
                        .save_session(&session)
                        .and_then(|_| store.save_panel(&panel))
                        .err();
                    if let Some(message) = error.clone() {
                        proxy.post(move |a| a.notice("error", &format!("偏好未保存。{message}")));
                    }
                }
                Op::ApplyImport(call, apply) => {
                    let answer = apply(&store);
                    proxy.post(move |a| a.result(Some(call), answer));
                }
                Op::Request(call, cmd, args, path) => {
                    if cmd == "settings:import" {
                        let prepared = path
                            .as_deref()
                            .ok_or_else(|| "请选择配置文件".to_owned())
                            .and_then(Store::prepare_api_import);
                        proxy.post(move |a| match prepared {
                            Err(e) => a.result(Some(call), Err(e)),
                            Ok((prompt, apply)) => {
                                if a.closing || a.restoring || !a.confirm_action(&prompt) {
                                    a.result(Some(call), Ok(json!({"cancelled":true})));
                                } else if a
                                    .jobs
                                    .send(Op::ApplyImport(call, Box::new(apply)))
                                    .is_err()
                                {
                                    a.result(Some(call), Err("后台服务已结束".into()));
                                }
                            }
                        });
                        continue;
                    }
                    if cmd == "settings:test" {
                        let e = engine.clone();
                        let p = proxy.clone();
                        rt.spawn(async move {
                            let response = e.request("settings:test", args, None).await;
                            p.post(move |a| a.result(Some(call), response));
                        });
                        continue;
                    }
                    let answer = if let Some(e) = error
                        .as_ref()
                        .filter(|_| matches!(cmd.as_str(), "data:backup" | "data:restore"))
                    {
                        Err(format!("无法保存当前会话，本次操作已取消。{e}"))
                    } else {
                        work(&store, &engine, &rt, &cmd, args, path)
                    };
                    proxy.post(move |app| {
                        if cmd == "settings:save"
                            && let Ok(s) = &answer
                        {
                            app.browser.defaults = s["defaultSites"].clone();
                        }
                        if cmd == "data:ack" && answer.is_ok() {
                            app.announce = false;
                        }
                        let restore = cmd == "data:restore";
                        let restart = restore && answer.is_ok();
                        if restore && !restart {
                            app.restoring = false;
                        }
                        app.result(Some(call), answer);
                        if restart {
                            app.restart = Some(false);
                            app.quit();
                        }
                    });
                }
                Op::Quit => {
                    let result = rt
                        .block_on(engine.request("engine:shutdown", json!([]), None))
                        .and_then(|_| error.map_or(Ok(()), Err));
                    proxy.post(move |a| a.stopped(result));
                    break;
                }
            }
        }
    });
    (tx, worker)
}

impl App {
    pub fn result(&mut self, call: Option<Call>, outcome: Answer) {
        // A state response must follow the events that produced that state.
        self.flush_panels();
        let Some(call) = call else {
            if let Err(e) = outcome {
                self.notice("error", &e);
            }
            return;
        };
        let view = match call.role {
            Role::Toolbar => Some(&self.toolbar),
            Role::Collector => Some(&self.collector),
            Role::Orb => self.orb.view.as_ref(),
            Role::Page => None,
        };
        if let Some(view) = view {
            let _ = view.send(&match outcome {
                Ok(result) => json!({"id":call.id,"result":result}),
                Err(e) => json!({"id":call.id,"error":e}),
            });
        }
    }
    pub fn shortcut(&mut self, command: &str) {
        if self.closing || self.restoring {
            return;
        }
        let r = match command {
            "page:collect" => self.snapshot(None),
            "orb:minimize" => self.minimize(),
            _ => self.browser_request(command, &[]),
        };
        if let Err(e) = r {
            self.notice("error", &e.to_string());
        }
    }
    pub fn request(&mut self, call: Call, cmd: &str, args: Vec<Value>) {
        match self.invoke(call, cmd, args) {
            Ok(None) => {}
            Ok(Some(v)) => self.result(Some(call), Ok(v)),
            Err(e) => self.result(Some(call), Err(e.to_string())),
        }
    }
    fn invoke(&mut self, call: Call, cmd: &str, args: Vec<Value>) -> Result<Option<Value>> {
        ensure!(ui::allowed(call.role, cmd), "没有操作权限");
        ensure!(!self.restoring && !self.closing, "正在恢复数据或退出程序");
        let arg = args.first().and_then(Value::as_str).unwrap_or_default();
        let mut path = None;
        let mut args = Value::Array(args.clone());
        let confirm = match cmd {
            "archive:clear" => {
                Some("确定清空所有历史归档、原始采集池和判定缓存？此操作无法撤销。".to_string())
            }
            "archive:remove-day" => Some(format!("确定删除 {arg} 的全部归档？此操作无法撤销。")),
            "archive:remove-item" => Some(format!("确定删除 {arg} 的这条归档？此操作无法撤销。")),
            "cache:clear" => {
                Some("确定清空筛选缓存？已有归档会保留，之后筛选可能产生新的模型费用。".to_string())
            }
            "data:restore" => Some(format!(
                "确定从备份 {arg} 恢复？\n将停止采集和筛选，先备份当前数据，然后替换归档、设置及会话并重新启动。"
            )),
            "settings:save"
                if args[0]["clearApiKey"] == true || args[0]["clearFallbackApiKey"] == true =>
            {
                Some("确认清除选中的模型密钥？需要再次使用时请重新填写。".to_string())
            }
            _ => None,
        };
        if let Some(text) = confirm
            && !self.confirm_action(&text)
        {
            return Ok(Some(json!({"ok":false,"cancelled":true,"canceled":true})));
        }
        match cmd {
            "browser:ready" => {
                self.handshake(call.role);
                return Ok(Some(self.state()));
            }
            "sites:default" => return Ok(Some(self.browser.defaults.clone())),
            "page:collect" => {
                self.snapshot(Some(call))?;
                return Ok(None);
            }
            "result:copy" | "orb:copy-text" => self.copy_text(arg)?,
            "orb:minimize" => self.minimize()?,
            "files:menu" => {
                self.files_menu()?;
            }
            "data:open" | "data:backups" => {
                let path = if cmd == "data:open" {
                    self.store.root()
                } else {
                    self.store.backups()
                };
                if !self.isolated {
                    std::fs::create_dir_all(path)?;
                    platform::shell_open(path)?;
                }
            }
            _ if cmd.starts_with("orb:") => self.orb_request(cmd, &args)?,
            _ if cmd.starts_with("tabs:")
                || cmd.starts_with("nav:")
                || cmd.starts_with("collector:") =>
            {
                self.browser_request(cmd, args.as_array().context("浏览器参数错误")?)?
            }
            _ => {
                if cmd == "settings:import" {
                    path = match arg {
                        "file" => self.api_import_path(),
                        "legacy" => Some(
                            self.store
                                .root()
                                .parent()
                                .context("找不到旧版资料目录")?
                                .join("Search Agent")
                                .join("agent-settings.json"),
                        ),
                        _ => anyhow::bail!("无效的配置来源"),
                    };
                    if path.is_none() {
                        return Ok(Some(json!({"cancelled":true})));
                    }
                } else if cmd == "archive:export" {
                    let name = if arg.is_empty() { "全部" } else { arg };
                    path = self.export_path(&format!("Search Agent 归档 {name}.md"));
                    if path.is_none() {
                        return Ok(Some(json!({"canceled":true})));
                    }
                }
                if cmd == "data:ack" {
                    args = json!([self.migration["checkedAt"]]);
                }
                if matches!(cmd, "data:restore" | "data:backup") {
                    self.persist();
                }
                self.jobs
                    .send(Op::Request(call, cmd.into(), args, path))
                    .map_err(|_| anyhow::anyhow!("后台服务已结束"))?;
                if cmd == "data:restore" {
                    self.restoring = true;
                }
                return Ok(None);
            }
        }
        Ok(Some(json!({"ok":true})))
    }
    pub fn confirm_action(&mut self, message: &str) -> bool {
        #[cfg(feature = "desktop-qa")]
        if self.isolated {
            return std::mem::take(&mut self.qa.confirm);
        }
        !self.isolated && platform::confirm(self.hwnd(), message)
    }
    fn api_import_path(&self) -> Option<PathBuf> {
        use windows::{
            Win32::UI::Controls::Dialogs::*,
            core::{PWSTR, w},
        };
        #[cfg(feature = "desktop-qa")]
        if self.isolated {
            return ["agent-settings.json", "import-config.ps1"]
                .into_iter()
                .map(|name| self.downloads.join(name))
                .find(|file| file.is_file());
        }
        if self.isolated {
            return None;
        }
        let mut file = [0u16; 4096];
        let mut info = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: self.hwnd(),
            lpstrFilter: w!("API 配置 (*.json;*.ps1)\0*.json;*.ps1\0"),
            lpstrTitle: w!("导入 API 配置（仅读取，不执行脚本）"),
            lpstrFile: PWSTR(file.as_mut_ptr()),
            nMaxFile: file.len() as u32,
            Flags: OFN_FILEMUSTEXIST
                | OFN_PATHMUSTEXIST
                | OFN_NOCHANGEDIR
                | OFN_EXPLORER
                | OFN_DONTADDTORECENT,
            ..Default::default()
        };
        // SAFETY: the owner and buffer remain valid for the modal call.
        if !unsafe { GetOpenFileNameW(&mut info) }.as_bool() {
            return None;
        }
        let n = file.iter().position(|c| *c == 0)?;
        Some(PathBuf::from(String::from_utf16(&file[..n]).ok()?))
    }
    fn export_path(&mut self, name: &str) -> Option<PathBuf> {
        #[cfg(feature = "desktop-qa")]
        if self.isolated {
            return self.qa.export.take();
        }
        if self.isolated {
            None
        } else {
            platform::save_dialog(self.hwnd(), name)
        }
    }
    fn copy_text(&mut self, text: &str) -> Result<()> {
        ensure!(
            !text.is_empty() && text.len() <= 4 * 1024 * 1024,
            "没有可复制的内容或文本过长"
        );
        if self.isolated {
            #[cfg(feature = "desktop-qa")]
            {
                if crate::qa::station::active() {
                    crate::qa::station::round_trip(self.hwnd(), text)?;
                    self.qa.native_copies += 1;
                }
                self.qa.copied = text.to_string();
            }
        } else {
            platform::copy(self.hwnd(), text)?;
        }
        Ok(())
    }
}
