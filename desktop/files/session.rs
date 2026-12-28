//! Operate only on responses from this WebView. The browser owns every request,
//! including POST, redirects, referrer policy, SameSite cookies and Blob URLs.
use super::store::{is_pdf, pdf_path};
use anyhow::Result;
use search_agent::webview::{View, flag, wide};
use serde_json::{Value, json};
use std::rc::Rc;
use url::Url;
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::core::{HSTRING, Interface, w};

pub enum LinkEvent {
    Document(String),
    Blob(String),
    Context(String, String),
    Error(&'static str),
}
type SendEvent = Rc<dyn Fn(LinkEvent)>;
const DENIED: &str = "文件下载失败，请检查登录状态或访问权限。";

fn pdf_headers(info: &Value) -> Option<Value> {
    let status = info["responseStatusCode"].as_i64()?;
    let url = info["request"]["url"].as_str()?;
    if !(200..300).contains(&status)
        || info["resourceType"] != "Document"
        || !(url.starts_with("http://") || url.starts_with("https://"))
    {
        return None;
    }
    let headers = info["responseHeaders"].as_array()?;
    let header = |key: &str| {
        headers
            .iter()
            .find(|v| {
                v["name"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(key))
            })
            .and_then(|v| v["value"].as_str())
            .unwrap_or("")
    };
    let disposition = header("content-disposition");
    if !is_pdf(header("content-type"), url)
        || disposition
            .split(';')
            .next()?
            .trim()
            .eq_ignore_ascii_case("attachment")
    {
        return None;
    }
    let mut result = headers.clone();
    result.retain(|h| {
        !h["name"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("content-disposition"))
    });
    let tail = disposition.find(';').map_or("", |i| &disposition[i..]);
    result.push(json!({"name":"Content-Disposition","value":format!("attachment{tail}")}));
    Some(json!({"requestId":info["requestId"],"responseCode":status,"responseHeaders":result}))
}

fn protocol(
    web: &ICoreWebView2,
    method: &str,
    args: Value,
    failed: impl FnOnce() + 'static,
) -> windows::core::Result<()> {
    unsafe {
        web.CallDevToolsProtocolMethod(
            &HSTRING::from(method),
            &HSTRING::from(args.to_string()),
            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, _| {
                if hr.is_err() {
                    failed()
                }
                Ok(())
            })),
        )
    }
}
fn resume(web: &ICoreWebView2, args: Value) -> windows::core::Result<()> {
    protocol(web, "Fetch.continueRequest", args, || {})
}

fn intercept(web: &ICoreWebView2, send: SendEvent) -> Result<()> {
    unsafe {
        let receiver = web.GetDevToolsProtocolEventReceiver(w!("Fetch.requestPaused"))?;
        let errors = send.clone();
        receiver.add_DevToolsProtocolEventReceived(
            &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |sender, args| {
                let (Some(web), Some(event)) = (sender, args) else {
                    return Ok(());
                };
                let data = wide(|p| event.ParameterObjectAsJson(p));
                let Ok(info) = serde_json::from_str::<Value>(&data) else {
                    // Never leave navigations paused on malformed protocol data.
                    return protocol(&web, "Fetch.disable", json!({}), || {});
                };
                let pass = json!({"requestId":info["requestId"]});
                let Some(replacement) = pdf_headers(&info) else {
                    if matches!(info["responseStatusCode"].as_i64(), Some(401 | 403))
                        || info["request"]["url"].as_str().is_some_and(pdf_path)
                            && info["responseStatusCode"]
                                .as_i64()
                                .is_some_and(|s| s >= 400)
                    {
                        errors(LinkEvent::Error(DENIED));
                    }
                    return resume(&web, pass);
                };
                let fallback = web.clone();
                let retry = pass.clone();
                if protocol(&web, "Fetch.continueResponse", replacement, move || {
                    let _ = resume(&fallback, retry);
                })
                .is_err()
                {
                    return resume(&web, pass);
                }
                Ok(())
            })),
            &mut 0,
        )?;
        // No debugging endpoint, synthetic request, extra headers or response body.
        // Fetch/XHR, service resources and IPC never enter this interceptor.
        let patterns = json!({"patterns":[
           {"urlPattern":"http://*","resourceType":"Document","requestStage":"Response"},
           {"urlPattern":"https://*","resourceType":"Document","requestStage":"Response"}
        ]});
        protocol(web, "Fetch.enable", patterns, move || {
            send(LinkEvent::Error(
                "无法启用 PDF 自动下载，请使用网页中的下载入口。",
            ))
        })?;
    }
    Ok(())
}

pub fn monitor(view: &View, send: impl Fn(LinkEvent) + 'static) -> Result<()> {
    let send: SendEvent = Rc::new(send);
    let web = &view.web;
    intercept(web, send.clone())?;
    // No web messages, exposed objects or application commands. Every document
    // keeps its own native context-menu hit until use or expiry. Even equal URLs
    // in sibling frames do not identify the same DOM node or document.
    const LINKS: &str = r#"
    (() => {
      let last;
      const random = crypto.getRandomValues.bind(crypto);
      const now = performance.now.bind(performance);
      addEventListener('contextmenu', event => {
        if (!event.isTrusted) return;
        last = null;
        const link = event.composedPath().find(el =>
          el instanceof HTMLAnchorElement || el instanceof HTMLAreaElement);
        if (!link || !link.hasAttribute('href')) return;
        const token = Array.from(random(new Uint32Array(4)),n => n.toString(16).padStart(8,'0')).join('');
        last = {link, href:link.href, page:location.href, token, time:now()};
      }, true);
      Object.defineProperty(globalThis, '__searchAgentContextLink', {value: token => {
        if (!last || now()-last.time > 120000 || !last.link.isConnected ||
            last.link.ownerDocument !== document || last.link.href !== last.href ||
            location.href !== last.page) return null;
        if (token === undefined) return [last.page,last.href,last.token];
        if (token !== last.token) return false;
        const {link,href} = last;
        last = null;
        const a = document.createElement('a');
        a.href = href;
        a.download = link.download || '';
        a.target = '_blank';
        a.rel = link.relList.contains('noreferrer') ? 'noreferrer' : 'noopener';
        a.referrerPolicy = link.referrerPolicy;
        a.click();
        return true;
      }});
    })();

    // A same-tab navigation can release the creator's Blob URL. Check the
    // browser's MIME type before leaving the document. Never inspect HTML bytes.
    (() => {
      if (!/^https?:$/.test(location.protocol)) return;
      let pass = null, sequence = 0;
      globalThis.navigation?.addEventListener('navigate', e => {
        const url = e.destination.url, ticket = ++sequence;
        if (pass === url) { pass = null; return; }
        if (!e.isTrusted || e.defaultPrevented || !e.cancelable ||
            !url.startsWith('blob:') || e.downloadRequest != null ||
            e.navigationType === 'traverse' || new URL(url).origin !== location.origin) return;
        e.preventDefault();
        const resume = () => {
          if (ticket !== sequence) return;
          pass = url;
          if (e.navigationType === 'replace') location.replace(url);
          else location.assign(url);
        };
        fetch(url).then(r => {
          if (ticket !== sequence) return;
          if (!/^application\/(?:pdf|x-pdf)(?:;|$)/i.test(r.headers.get('content-type') || '')) {
            resume();
            return;
          }
          const a = document.createElement('a');
          a.href = url;
          a.download = '文档.pdf';
          a.click();
        }, resume);
      });
    })();
    // WebView2 can omit the Referer on Ctrl+click. Use the normal _blank path
    // while respecting the link's and the document's own referrer policy.
    addEventListener('DOMContentLoaded', () => {
      addEventListener('click', event => {
        if (!event.isTrusted || event.defaultPrevented || !event.ctrlKey ||
            event.altKey || event.shiftKey || event.button !== 0) return;
        const link = event.composedPath().find(el => el instanceof HTMLAnchorElement);
        if (!link || !link.hasAttribute('href') || link.hasAttribute('download') ||
            link.origin !== location.origin || !/^https?:$/.test(link.protocol)) return;
        const target = document.createElement('a');
        target.href = link.href;
        target.target = '_blank';
        target.referrerPolicy = link.referrerPolicy;
        target.rel = link.rel;
        target.relList.add('noopener');
        event.preventDefault();
        target.click();
      });
    }, {once:true});
    "#;
    unsafe {
        web.AddScriptToExecuteOnDocumentCreated(
            &HSTRING::from(LINKS),
            &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(()))),
        )?;
    }
    unsafe {
        let v = web.cast::<ICoreWebView2_2>()?;
        let observer = send.clone();
        v.add_WebResourceResponseReceived(
            &WebResourceResponseReceivedEventHandler::create(Box::new(move |sender, args| {
                let Some(a) = args else { return Ok(()) };
                let response = a.Response()?;
                let mut status = 0;
                response.StatusCode(&mut status)?;
                if !(200..300).contains(&status) {
                    return Ok(());
                }
                let mime = wide(|p| response.Headers()?.GetHeader(w!("Content-Type"), p));
                if !mime.to_ascii_lowercase().starts_with("application/") {
                    return Ok(());
                }
                let req = a.Request()?;
                let url = wide(|p| req.Uri(p));
                if is_pdf(&mime, &url) && wide(|p| req.Method(p)) == "GET" {
                    // Do not pass another frame's signed URL into top-level script.
                    // Cross-origin PDF.js reads must come from this page's origin.
                    let Some(web) = sender else { return Ok(()) };
                    let source = wide(|p| web.Source(p));
                    let origin = wide(|p| req.Headers()?.GetHeader(w!("Origin"), p));

                    let referer = wide(|p| req.Headers()?.GetHeader(w!("Referer"), p));
                    if let Ok(page) = Url::parse(&source)
                        && matches!(page.scheme(), "http" | "https")
                        && (source.split('#').next() == Some(referer.as_str())
                            || origin == page.origin().ascii_serialization())
                    {
                        observer(LinkEvent::Document(url));
                    }
                }
                Ok(())
            })),
            &mut 0,
        )?;
        let blob = send.clone();
        web.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                if let (Some(web), Some(a)) = (sender, args) {
                    let url = wide(|p| web.Source(p));
                    if url.starts_with("blob:") && flag(|p| a.IsSuccess(p)) {
                        let emit = blob.clone();
                        let _ = View::execute(&web, None, "document.contentType", move |mime| {
                            if mime.as_str().is_some_and(|m| is_pdf(m, &url)) {
                                emit(LinkEvent::Blob(url));
                            }
                        });
                    }
                }
                Ok(())
            })),
            &mut 0,
        )?;
        let env = v.Environment()?.cast::<ICoreWebView2Environment9>()?;
        web.cast::<ICoreWebView2_11>()?.add_ContextMenuRequested(
            &ContextMenuRequestedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let target = args.ContextMenuTarget()?;
                    if !flag(|p| target.HasLinkUri(p)) {
                        return Ok(());
                    }
                    let source = wide(|p| target.FrameUri(p));
                    let url = wide(|p| target.LinkUri(p));
                    let send = send.clone();
                    let item = env.CreateContextMenuItem(
                        w!("下载并打开文件（当前登录态）"),
                        None,
                        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
                    )?;
                    item.add_CustomItemSelected(
                        &CustomItemSelectedEventHandler::create(Box::new(move |_, _| {
                            send(LinkEvent::Context(source.clone(), url.clone()));
                            Ok(())
                        })),
                        &mut 0,
                    )?;
                    args.MenuItems()?.InsertValueAtIndex(0, &item)?;
                }
                Ok(())
            })),
            &mut 0,
        )?;
    }
    Ok(())
}
pub fn request(
    view: &View,
    origin: &str,
    url: &str,
    done: impl FnOnce(bool) + 'static,
) -> Result<()> {
    let script = format!(
        r#"(() => {{
          if (location.href !== {}) return false;
          const a = document.createElement('a');
          a.href = {};
          a.download = '';
          a.target = '_blank';
          a.rel = 'noopener';
          for (const link of document.links) {{
            if (link.href !== a.href) continue;
            if (link.relList.contains('noreferrer')) a.relList.add('noreferrer');
            if (link.referrerPolicy) a.referrerPolicy = link.referrerPolicy;
          }}
          a.click();
          return true;
        }})()"#,
        json!(origin),
        json!(url)
    );
    View::execute(&view.web, None, &script, move |ok| done(ok == true))
}

type Frame = Option<ICoreWebView2Frame2>;

// Neither the probe nor the click script contains a URL. Compare both URIs to
// WebView2's native hit in Rust, then issue a single-use token only to the exact
// frame object. A changed page/link or more than one matching hit fails closed.
pub fn request_context(view: &View, source: String, url: String, done: impl Fn(bool) + 'static) {
    let mut targets = vec![None];
    targets.extend(view.frames().into_iter().map(Some));
    let probe = ContextProbe {
        web: view.web.clone(),
        targets,
        source,
        url,
        found: None,
        done: Rc::new(done),
    };
    probe.step();
}
struct ContextProbe {
    web: ICoreWebView2,
    targets: Vec<Frame>,
    source: String,
    url: String,
    found: Option<(Frame, String)>,
    done: Rc<dyn Fn(bool)>,
}
impl ContextProbe {
    fn step(mut self) {
        let fail = self.done.clone();
        let web = self.web.clone();
        let result = if let Some(frame) = self.targets.pop() {
            let target = frame.clone();
            View::execute(
                &web,
                frame.as_ref(),
                "globalThis.__searchAgentContextLink?.()",
                move |hit| {
                    if hit[0] == self.source && hit[1] == self.url {
                        let Some(token) = hit[2]
                            .as_str()
                            .filter(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
                        else {
                            (self.done)(false);
                            return;
                        };
                        if self.found.is_some() {
                            (self.done)(false);
                            return;
                        }
                        self.found = Some((target, token.to_owned()));
                    }
                    self.step()
                },
            )
        } else if let Some((target, token)) = self.found {
            let script = format!("globalThis.__searchAgentContextLink?.('{token}')");
            View::execute(&web, target.as_ref(), &script, move |ok| {
                (self.done)(ok == true)
            })
        } else {
            (self.done)(false);
            return;
        };
        if result.is_err() {
            fail(false);
        }
    }
}

// A completed navigation download commonly leaves an untouched about:blank
// popup. Closing any other page (including a populated blank document) is unsafe.
pub fn untouched(view: &View) -> bool {
    view.source() == "about:blank"
        && view.title().is_empty()
        && unsafe { !flag(|p| view.web.CanGoBack(p)) && !flag(|p| view.web.CanGoForward(p)) }
}
pub fn inspect_empty_popup(view: &View, done: impl FnOnce(bool) + 'static) -> Result<()> {
    if !untouched(view) {
        done(false);
        return Ok(());
    }
    view.eval(
        r#"location.href==='about:blank' && document.head?.childElementCount===0 &&
        document.body?.childNodes.length===0 && document.documentElement?.attributes.length===0"#,
        move |value| done(value == true),
    )
}
