use crate::{app::dispatch, platform};
pub use search_agent::panels::{Request, allowed, html};
use search_agent::webview::{Role, View, wide};
use webview2_com::{
    Microsoft::Web::WebView2::Win32::*, NavigationCompletedEventHandler, ProcessFailedEventHandler,
    WebMessageReceivedEventHandler,
};

#[derive(Debug, Clone, Copy)]
pub struct Call {
    pub role: Role,
    pub id: u64,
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
