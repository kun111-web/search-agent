//! Native host boundary. The web process has no access to these symbols, paths,
//! or callbacks. Only AppKit can post a file selected in a native dialog.
use crate::{
    commands,
    engine::{BrowserAction, BrowserCommand, Engine},
    navigation,
    panels::{self, Request, Role},
    scripts,
    storage::Store,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char},
    fs::{DirBuilder, File, OpenOptions},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    ptr,
    sync::{Arc, Mutex, mpsc},
    thread,
};
use tokio::{runtime::Builder, sync::oneshot};

type Answer = Result<Value, String>;
type Receiver = extern "C" fn(*const c_char);
type Replies = Arc<Mutex<HashMap<u64, oneshot::Sender<Answer>>>>;
type Import = Box<dyn FnOnce(&Store) -> Answer>;

struct Native {
    jobs: mpsc::Sender<Job>,
    worker: thread::JoinHandle<bool>,
    replies: Replies,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
enum Job {
    Persist {
        session: Value,
        panel: Value,
    },
    Invoke {
        token: u64,
        channel: String,
        args: Vec<Value>,
        path: Option<PathBuf>,
    },
    Import {
        token: u64,
        confirmed: bool,
    },
    Reply {
        token: u64,
        result: Option<Value>,
        error: Option<String>,
    },
}

fn role(name: &str) -> Option<Role> {
    Some(match name {
        "chrome" => Role::Toolbar,
        "collector" => Role::Collector,
        "orb" => Role::Orb,
        "newtab" => Role::Page,
        _ => return None,
    })
}

fn validated(role: Role, raw: &str) -> Option<String> {
    if raw.len() > 4 * 1024 * 1024 {
        return None;
    }
    let req: Request = serde_json::from_str(raw).ok()?;
    let cmd = req.channel.as_str();
    if !(1..=9_007_199_254_740_991).contains(&req.id) || !panels::allowed(role, cmd) {
        return None;
    }
    let a = req.args.as_slice();
    let s = |v: &Value| v.as_str().is_some_and(|s| s.len() <= 32768);
    let id = |v: &Value| {
        v.as_str()
            .is_some_and(|s| s.parse::<u64>().is_ok_and(|n| n > 0))
    };
    let valid = match cmd {
        "tabs:navigate" | "filter:start" | "archive:remove-day" | "data:restore" => {
            matches!(a, [v] if s(v))
        }
        "tabs:create" => a.is_empty() || matches!(a,[v] if s(v)),
        "tabs:close" | "tabs:activate" => matches!(a,[v] if id(v)),
        "settings:import" => matches!(a, [v] if v == "file"),
        "settings:save" => matches!(a,[v] if v.is_object()),
        "archive:export" => a.is_empty() || matches!(a,[v] if v.is_null() || s(v)),
        "archive:day" => {
            matches!(a,[v, rest @ ..] if s(v) && rest.len() <= 2 && rest.iter().all(Value::is_u64))
        }
        "archive:remove-item" => matches!(a,[v,k] if s(v) && s(k)),
        "collect:start" => {
            matches!(a,[v,Value::Array(ids)] if s(v) && ids.len()<=2 && ids.iter().all(id))
        }
        "orb:expanded" | "orb:interactive" => matches!(a, [Value::Bool(_)]),
        "orb:font-step" => matches!(a,[v] if matches!(v.as_i64(), Some(-1 | 1))),
        "orb:copy-text" | "result:copy" => matches!(a,[Value::String(v)] if !v.is_empty()),
        _ => a.is_empty(),
    };
    valid.then(|| commands::confirmation(cmd, &Value::Array(req.args)).unwrap_or_default())
}

// Pure operations only. Unknown commands return NULL, distinct from an empty string.
fn query(cmd: &str, value: &str, other: &str) -> Option<String> {
    Some(match cmd {
        "html" => panels::html(role(value)?),
        "authorize" => return validated(role(value)?, other),
        "normalize" => return navigation::normalize(value),
        "valid" if navigation::valid_address(value) => String::new(),
        "same" if navigation::same_page(value, other) => String::new(),
        "blob" if navigation::blob_allowed(value, other) => String::new(),
        "probe" => format!(
            "(()=>{{let r={};if(!r){{{};r={}}}return r;}})()",
            scripts::DRAIN,
            scripts::INSTALL,
            scripts::DRAIN
        ),
        "drain" => scripts::DRAIN.to_owned(),
        "extract" => format!(
            "(()=>{{const s={};s.title=document.title.slice(0,256);return s;}})()",
            scripts::EXTRACT
        ),
        "refresh" => scripts::REFRESH.to_owned(),
        "remove" => scripts::REMOVE.to_owned(),
        _ => return None,
    })
}

// SAFETY: Core.h requires non-null, NUL-terminated strings alive through each
// call. No C pointer is retained. The host retains the handle until sa_stop.
unsafe fn input<'a>(raw: *const c_char) -> Option<&'a str> {
    if raw.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(raw) }.to_str().ok()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sa_query(
    cmd: *const c_char,
    value: *const c_char,
    other: *const c_char,
) -> *mut c_char {
    let run = || unsafe { query(input(cmd)?, input(value)?, input(other)?) };
    run()
        .and_then(|s| CString::new(s).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sa_free(value: *mut c_char) {
    if !value.is_null() {
        drop(unsafe { CString::from_raw(value) });
    }
}

fn send(receive: Receiver, value: Value) {
    if let Ok(message) = CString::new(value.to_string()) {
        receive(message.as_ptr());
    }
}
fn answer(receive: Receiver, token: u64, result: Answer) {
    send(
        receive,
        match result {
            Ok(v) => json!({"type":"result","token":token,"result":v}),
            Err(e) => json!({"type":"result","token":token,"error":e}),
        },
    );
}

fn browser(receive: Receiver, replies: &Replies, command: BrowserCommand) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let token = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut data = json!({"type":"browser","id":command.id,"token":token});
    data["action"] = json!(match command.action {
        BrowserAction::Resolve => "resolve",
        BrowserAction::Navigate(url) => {
            data["url"] = json!(url);
            "navigate"
        }
        BrowserAction::Poll {
            snapshot,
            expected_url,
        } => {
            data["url"] = json!(expected_url);
            data["snapshot"] = json!(snapshot);
            "poll"
        }
        BrowserAction::Refresh => "refresh",
        BrowserAction::Reload => "reload",
        BrowserAction::Retire => "retire",
        BrowserAction::ScrollTop => "scroll",
    });
    if !command.reply.is_closed() {
        let Ok(mut pending) = replies.lock() else {
            return;
        };
        pending.retain(|_, reply| !reply.is_closed());
        pending.insert(token, command.reply);
    }
    send(receive, data);
}

fn lock(root: &Path) -> Result<File, String> {
    if !root.is_absolute() || root.ancestors().any(|p| p.is_symlink()) {
        return Err("资料目录不能是符号链接".into());
    }
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)
        .map_err(|_| "无法建立资料目录，请检查访问权限和可用空间")?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join("instance.lock"))
        .map_err(|_| "无法打开资料锁，请检查目录权限")?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err("资料锁不是普通文件".into());
    }
    file.try_lock()
        .map_err(|_| "已有 Search Agent 正在使用此资料目录，请在程序坞中打开现有窗口")?;
    Ok(file)
}

fn run(
    support: PathBuf,
    receive: Receiver,
    jobs: mpsc::Receiver<Job>,
    replies: Replies,
) -> Result<(), String> {
    let store = Store::new(
        support.join("Search Agent"),
        support.join("Search Agent Backups"),
    );
    let _instance = lock(store.root())?;
    let migration = store.migrate()?;
    let startup = json!({
        "type":"ready", "session":store.read_session()?, "panel":store.read_panel()?,
        "sites":store.public_settings()?["defaultSites"],
        "announce":migration["legacy"]==true && !store.acknowledged(&migration),
        "migration":migration,
    });
    let runtime = Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .map_err(|_| "无法创建后台服务")?;
    let engine = {
        let _enter = runtime.enter();
        Engine::spawn(
            store.clone(),
            move |event| send(receive, json!({"type":"event","data":event})),
            move |cmd| browser(receive, &replies, cmd),
        )
    };
    send(receive, startup);
    let mut last_error = None;
    let mut import: Option<(u64, Import)> = None;
    let mut restored = false;
    let updates = crate::updates::Updater::default();
    let mut _update_image = None;
    for job in jobs {
        if restored {
            continue;
        }
        match job {
            Job::Persist { session, panel } => {
                last_error = store
                    .save_session(&session)
                    .and_then(|_| store.save_panel(&panel))
                    .err();
                if let Some(e) = &last_error {
                    send(receive, json!({"type":"warning","message":e}));
                }
            }
            Job::Import { token, confirmed } => {
                let result = match import.take() {
                    Some((old, apply)) if old == token => {
                        if confirmed {
                            apply(&store)
                        } else {
                            Ok(json!({"cancelled":true}))
                        }
                    }
                    _ => Err("导入预览已失效，请重新选择".into()),
                };
                answer(receive, token, result);
            }
            Job::Invoke {
                token,
                channel,
                args,
                path,
            } => {
                let cmd = channel.as_str();
                let mut args = Value::Array(args);
                if !panels::allowed(Role::Collector, cmd) {
                    answer(receive, token, Err("无权调用此命令".into()));
                    continue;
                }
                if cmd == "settings:import" {
                    if import.is_some() {
                        answer(receive, token, Err("请先完成当前导入".into()));
                        continue;
                    }
                    match path
                        .as_deref()
                        .ok_or_else(|| "请选择配置文件".to_string())
                        .and_then(Store::prepare_api_import)
                    {
                        Ok((message, apply)) => {
                            import = Some((token, Box::new(apply)));
                            send(
                                receive,
                                json!({"type":"preview","token":token,"message":message}),
                            );
                        }
                        Err(e) => answer(receive, token, Err(e)),
                    }
                    continue;
                }
                if cmd == "updates:check" {
                    let client = updates.clone();
                    runtime.spawn(async move {
                        answer(
                            receive,
                            token,
                            client.check(crate::updates::Kind::Mac).await,
                        );
                    });
                    continue;
                }
                if cmd == "updates:install" {
                    let mut stage = || -> Answer {
                        if let Some(e) = last_error.as_ref() {
                            return Err(e.clone());
                        }
                        let package = updates.take()?;
                        let backup = commands::work(
                            &store,
                            &engine,
                            runtime.handle(),
                            "data:backup",
                            json!([]),
                            None,
                        )?;
                        store.verify(backup["id"].as_str().ok_or("备份编号无效")?)?;
                        let dir = tempfile::tempdir().map_err(|_| "无法创建更新目录")?;
                        let path = dir.path().join("Search Agent.dmg");
                        std::fs::write(&path, package.bytes()).map_err(|_| "无法写入更新")?;
                        if !package.matches(&std::fs::read(&path).map_err(|_| "无法读取更新")?)
                        {
                            return Err("更新镜像校验失败".into());
                        }
                        _update_image = Some(dir);
                        // Consumed by the native host only, never forwarded to WebKit.
                        Ok(json!({"image":path,"version":package.version()}))
                    };
                    answer(receive, token, stage());
                    continue;
                }
                if cmd == "settings:test" {
                    let e = engine.clone();
                    runtime.spawn(async move {
                        answer(receive, token, e.request("settings:test", args, None).await);
                    });
                    continue;
                }
                if cmd == "data:ack" {
                    args = json!([migration["checkedAt"]]);
                }
                let result = if let Some(e) = last_error
                    .as_ref()
                    .filter(|_| matches!(cmd, "data:backup" | "data:restore"))
                {
                    Err(format!("偏好未保存，本次操作已取消。{e}"))
                } else {
                    commands::work(&store, &engine, runtime.handle(), cmd, args, path)
                };
                restored = cmd == "data:restore" && result.is_ok();
                answer(receive, token, result);
            }
            Job::Reply { .. } => unreachable!(),
        }
    }
    runtime.block_on(engine.request("engine:shutdown", json!([]), None))?;
    runtime.shutdown_timeout(std::time::Duration::from_secs(3));
    if let Some(e) = last_error {
        return Err(e);
    }
    Ok(())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sa_start(support: *const c_char, receive: Receiver) -> *mut Native {
    let Some(support) = (unsafe { input(support) }).map(PathBuf::from) else {
        return ptr::null_mut();
    };
    let (jobs, rx) = mpsc::channel();
    let replies = Replies::default();
    let pending = replies.clone();
    let Ok(worker) = thread::Builder::new()
        .name("storage".into())
        .spawn(move || {
            if let Err(message) = run(support, receive, rx, pending) {
                send(receive, json!({"type":"failure","message":message}));
                return false;
            }
            true
        })
    else {
        return ptr::null_mut();
    };
    Box::into_raw(Box::new(Native {
        jobs,
        worker,
        replies,
    }))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sa_post(native: *const Native, raw: *const c_char) -> bool {
    let Some(handle) = (unsafe { native.as_ref() }) else {
        return false;
    };
    let Some(raw) = (unsafe { input(raw) }) else {
        return false;
    };
    if raw.len() > 48 * 1024 * 1024 {
        return false;
    }
    match serde_json::from_str::<Job>(raw) {
        Ok(Job::Reply {
            token,
            result,
            error,
        }) => {
            let Ok(mut replies) = handle.replies.lock() else {
                return false;
            };
            if let Some(reply) = replies.remove(&token) {
                let _ = reply.send(match error {
                    Some(e) => Err(e),
                    None => Ok(result.unwrap_or(Value::Null)),
                });
            }
            true
        }
        Ok(job) => handle.jobs.send(job).is_ok(),
        Err(_) => false,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sa_stop(native: *mut Native) -> bool {
    if native.is_null() {
        return false;
    }
    let Native { jobs, worker, .. } = *unsafe { Box::from_raw(native) };
    drop(jobs);
    worker.join().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_local_permissions_and_parameters() {
        let command = r#"{"channel":"settings:get","id":1,"args":[]}"#;
        assert_eq!(validated(Role::Collector, command).as_deref(), Some(""));
        for role in [Role::Page, Role::Toolbar, Role::Orb] {
            assert!(validated(role, command).is_none());
        }
        for raw in [
            r#"{"channel":"settings:get","id":0,"args":[]}"#,
            r#"{"channel":"settings:get","id":1,"args":["path"]}"#,
            r#"{"channel":"settings:import","id":1,"args":["legacy"]}"#,
            r#"{"channel":"collect:start","id":1,"args":["",["1","2","3"]]}"#,
            r#"{"channel":"engine:clear","id":1,"args":[]}"#,
            r#"{"channel":"settings:save","id":1,"args":[{}],"path":"/"}"#,
        ] {
            assert!(validated(Role::Collector, raw).is_none());
        }
        assert!(
            validated(
                Role::Collector,
                r#"{"channel":"archive:clear","id":1,"args":[]}"#
            )
            .is_some_and(|v| !v.is_empty())
        );
    }

    #[test]
    fn single_writer_and_no_lock_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let first = lock(&dir).unwrap();
        assert!(lock(&dir).is_err());
        drop(first);
        assert!(lock(&dir).is_ok());
        let link = dir.join("other");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(lock(&link).is_err());
    }
}
