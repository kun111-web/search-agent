//! Operations for the serial storage worker used by both desktop hosts.
use crate::{engine::Engine, storage::Store};
use serde_json::{Value, json};
use std::path::PathBuf;
use tokio::runtime::Handle;
type Answer = Result<Value, String>;

pub fn confirmation(cmd: &str, args: &Value) -> Option<String> {
    let arg = args[0].as_str().unwrap_or_default();
    match cmd {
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
    }
}

pub fn work(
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
