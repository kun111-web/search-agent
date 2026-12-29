//! Trusted, self-contained local views and the entire web-to-host command surface.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Toolbar,
    Collector,
    Orb,
    Page,
}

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
    #[cfg(target_os = "macos")]
    let script = script.replace("Ctrl+", "⌘");
    // HTML parsing normalizes CRLF, so hash the actual content seen by the DOM.
    let script = script.replace("\r\n", "\n");
    let hash = STANDARD.encode(Sha256::digest(script.as_bytes()));
    let policy = format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; img-src data:; style-src 'unsafe-inline'; script-src 'sha256-{hash}'\" />"
    );
    let mut html = String::with_capacity(template.len() + style.len() + script.len() + 512);
    #[cfg(target_os = "macos")]
    let template = template
        .replace("Ctrl+", "⌘")
        .replace("密钥按 Windows 当前用户加密保存", "密钥由 macOS 钥匙串保护");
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
pub fn allowed(role: Role, channel: &str) -> bool {
    match role {
        Role::Page => false,
        Role::Toolbar => matches!(
            channel,
            "browser:ready"
                | "files:menu"
                | "updates:install"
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
                | "updates:check"
                | "updates:install"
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
        for command in ["updates:check", "updates:install"] {
            assert!(allowed(Role::Collector, command));
            assert!(!allowed(Role::Page, command) && !allowed(Role::Orb, command));
            assert_eq!(
                allowed(Role::Toolbar, command),
                command == "updates:install"
            );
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
