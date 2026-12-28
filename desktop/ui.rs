use crate::{app::dispatch, platform};
use base64::{Engine, engine::general_purpose::STANDARD};
use search_agent::webview::{Role, View, wide};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use webview2_com::{
    Microsoft::Web::WebView2::Win32::*, NavigationCompletedEventHandler, ProcessFailedEventHandler,
    WebMessageReceivedEventHandler,
};

const BRIDGE: &str = include_str!("../src/bridge.js");

pub fn html(role: Role) -> String {
    macro_rules! components {
        ($name:literal) => {
            (
                $name,
                include_str!(concat!("../src/", $name, ".html")),
                include_str!(concat!("../src/", $name, ".css")),
                include_str!(concat!("../src/", $name, ".js")),
            )
        };
    }
    let (name, template, style, js) = match role {
        Role::Toolbar => components!("chrome"),
        Role::Collector => components!("collector"),
        Role::Orb => components!("orb"),
        Role::Page => components!("newtab"),
    };
    let mut script = if role == Role::Page {
        String::new()
    } else {
        BRIDGE.replace("__PANEL__", name)
    };
    script.push('\n');
    script.push_str(js);
    if role == Role::Collector {
        script.push('\n');
        script.push_str(include_str!("../src/data.js"));
    }
    // HTML parsing normalizes CRLF, so hash the actual content seen by the DOM.
    let script = script.replace("\r\n", "\n");
    let hash = STANDARD.encode(Sha256::digest(script.as_bytes()));
    let policy = format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; img-src data:; style-src 'unsafe-inline'; script-src 'sha256-{hash}'\" />"
    );
    let mut html = String::with_capacity(template.len() + style.len() + script.len() + 512);
    for line in template.lines() {
        if line.contains("Content-Security-Policy") {
            html.push_str(&policy);
        } else if line.contains("<link rel=\"stylesheet\"") {
            html.push_str("<style>");
            html.push_str(style);
            html.push_str("#app-issue{position:fixed;z-index:1000;bottom:6px;left:8px;right:8px;padding:8px;background:#fff3e0;color:#8b4200;border:1px solid #e3b877;border-radius:8px;cursor:pointer;white-space:pre-wrap}</style>");
        } else if line.contains("<script src=") {
            html.push_str("<script>");
            html.push_str(&script);
            html.push_str("</script>");
        } else {
            html.push_str(line);
        }
        html.push('\n');
    }
    html
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub id: u64,
    pub channel: String,
    pub args: Vec<Value>,
}
#[derive(Debug, Clone, Copy)]
pub struct Call {
    pub role: Role,
    pub id: u64,
}

pub fn allowed(role: Role, channel: &str) -> bool {
    match role {
        Role::Page => false,
        Role::Toolbar => matches!(
            channel,
            "browser:ready"
                | "files:menu"
                | "tabs:create"
                | "tabs:close"
                | "tabs:activate"
                | "tabs:navigate"
                | "nav:back"
                | "nav:forward"
                | "nav:reload"
                | "nav:home"
                | "nav:zoom-in"
                | "nav:zoom-out"
                | "nav:zoom-reset"
                | "page:collect"
                | "collector:toggle"
        ),
        Role::Collector => matches!(
            channel,
            "browser:ready"
                | "collector:close"
                | "sites:default"
                | "settings:get"
                | "settings:import"
                | "settings:save"
                | "settings:test"
                | "cache:stats"
                | "cache:clear"
                | "archive:days"
                | "archive:day"
                | "archive:remove-day"
                | "archive:remove-item"
                | "archive:clear"
                | "archive:export"
                | "agent:state"
                | "orb:minimize"
                | "collect:start"
                | "collect:stop"
                | "filter:start"
                | "filter:stop"
                | "result:copy"
                | "data:status"
                | "data:open"
                | "data:backups"
                | "data:backup"
                | "data:restore"
                | "data:report"
                | "data:ack"
        ),
        Role::Orb => matches!(
            channel,
            "orb:restore"
                | "orb:expanded"
                | "orb:drag-start"
                | "orb:drag-end"
                | "orb:resize-start"
                | "orb:resize-end"
                | "orb:mark-read"
                | "orb:copy-text"
                | "orb:interactive"
                | "orb:font-step"
        ),
    }
}
pub fn bind(view: &View) -> anyhow::Result<()> {
    let role = view.role;
    anyhow::ensure!(role != Role::Page, "只能连接本地界面");
    if role != Role::Orb {
        platform::accelerators(view)?;
    }
    unsafe {
        // A dead trusted renderer also loses the JS request table. Re-open
        // the shell from a saved session, with the same bounded retry policy
        // as a browser-process failure. GPU/utility recovery belongs to Edge.
        view.web.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                    args.ProcessFailedKind(&mut kind)?;
                    if matches!(
                        kind,
                        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                            | COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                    ) {
                        dispatch(crate::app::App::restart_after_browser_failure);
                    }
                }
                Ok(())
            })),
            &mut 0,
        )?;
        view.web.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |sender, args| {
                let (Some(sender), Some(args)) = (sender, args) else {
                    return Ok(());
                };
                if wide(|p| args.Source(p)) != "about:blank"
                    || wide(|p| sender.Source(p)) != "about:blank"
                {
                    return Ok(());
                }
                let raw = wide(|p| args.WebMessageAsJson(p));
                if raw.len() > 4 * 1024 * 1024 {
                    return Ok(());
                }
                if let Ok(req) = serde_json::from_str::<Request>(&raw)
                    && req.id > 0
                    && req.args.len() <= 4
                    && allowed(role, &req.channel)
                {
                    dispatch(move |a| a.request(Call { role, id: req.id }, &req.channel, req.args));
                }
                Ok(())
            })),
            &mut 0,
        )?;
        view.web.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                let ok = args.is_some_and(|a| search_agent::webview::flag(|p| a.IsSuccess(p)));
                dispatch(move |app| app.panel_ready(role, ok));
                Ok(())
            })),
            &mut 0,
        )?;
    }
    view.show_html(&html(role))
}

pub fn event(view: &View, channel: &str, data: &impl serde::Serialize) {
    #[derive(serde::Serialize)]
    struct Event<'a, T> {
        channel: &'a str,
        payload: &'a T,
    }
    let _ = view.send(&Event {
        channel,
        payload: data,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commands_and_pages_are_separated() {
        for channel in [
            "archive:clear",
            "data:restore",
            "settings:get",
            "settings:import",
            "tabs:navigate",
            "orb:copy-text",
        ] {
            assert!(!allowed(Role::Page, channel));
        }
        assert!(!allowed(Role::Toolbar, "data:restore"));
        assert!(!allowed(Role::Toolbar, "settings:import"));
        assert!(!allowed(Role::Orb, "settings:import"));
        assert!(allowed(Role::Collector, "settings:import"));
        assert!(!allowed(Role::Orb, "settings:get"));
        assert!(!allowed(Role::Collector, "orb:restore"));
        assert!(!html(Role::Page).contains("postMessage"));
        for role in [Role::Toolbar, Role::Collector, Role::Orb, Role::Page] {
            let h = html(role);
            assert!(h.contains("script-src 'sha256-") && !h.contains("<script src="));
            assert_eq!(h.matches("</script>").count(), 1);
        }
    }
}
