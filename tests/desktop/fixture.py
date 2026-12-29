"""A local, controlled news page and two model protocol peers. No internet."""
import json
import re
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit
from driver import dump


def check_composition(app, site, home):
    # Model composition events in the two real inputs. Even if a form submit
    # occurs while an IME is choosing a candidate it must not navigate.
    for target, field in ((home, "query"), ("toolbar", "url")):
        app.check("!!document.getElementById(" + dump(field) + ")", target)
        code = """((field, url) => {
            const input = document.getElementById(field);
            input.focus();
            input.dispatchEvent(new CompositionEvent('compositionstart', {data:'输入'}));
            input.value = url;
            input.form.requestSubmit();
            const kept = input.value === url && input === document.activeElement;
            input.dispatchEvent(new CompositionEvent('compositionend', {data:'输入完成'}));
            input.value = '';
            return kept;
        })(""" + dump(field) + "," + dump(site.url + "/ime-pending") + ")"
        assert app.js(code, target)
    time.sleep(0.25)
    assert "/ime-pending" not in site.hits


FEED = """<!doctype html><html lang=zh><meta charset=utf-8><title>__TITLE__</title>
<link rel=icon href="/favicon.svg">
<body><main><h1>__TITLE__</h1>
<a id=jump href="/more">查看详情</a> <a target=_blank id=popup href="/popup">新窗口</a>
<div id="feed"></div><div id="shadow"></div></main>
<script>
const shadow = document.querySelector('#shadow').attachShadow({mode:'open'});
const box = document.querySelector('#feed');
if (location.search.includes('shadow')) shadow.append(box);
const label=__LABEL__;
const emit = (msg, target=box) => {
  const a=document.createElement('article');
  const stamp=new Date();
  const t=document.createElement('time');
  t.dateTime=stamp.toISOString(); t.textContent=stamp.toTimeString().slice(0,8);
  const b=document.createElement('p');
  b.textContent=msg+'　这是本地测试服务发布的独立资料，正文包含足够信息供页面探针识别。';
  a.append(t,b);target.prepend(a);
};
window.addItem=(tag)=>{emit(label+'-'+tag);return true};
for(let n=0;n<3;n++) addItem('首批第'+n+'条');
if(location.search.includes('extra')) {
  emit(label+'-非主流附录',shadow);
  const frame=document.createElement('iframe');frame.id='frame';frame.src='/frame';
  document.body.append(frame);
}
window.ticks=0;setInterval(()=>{window.ticks++},350);
window.beginUpdates=(ms)=>setInterval(()=>addItem('定时发布'+String(ticks)),ms);
</script></body></html>"""

def check_settings_panel(app):
    # Same in the two native engines. QA builds answer with a synthetic release.
    assert app.js("""Array.from(document.querySelectorAll('#panel-settings > label:not(.option)'))
        .map(x=>x.querySelector('input,select').id).join(',') === 'api-format,base-url,api-key,model'
        && !el('advanced').open && !el('data-section').open && el('auto-update').checked""")
    app.check("el('update-status').textContent.includes('9.8.7') && !el('install-update').hidden")
    app.check("!document.getElementById('new-release').hidden", "toolbar")
    assert app.js("el('auto-update').parentElement.textContent.includes('仅在启动时')")
    app.js("(()=>{window.extraChecks=0;window.browser.onUpdate(()=>window.extraChecks++);return true})()", "toolbar")
    # Consent and installation are tested separately from background checks.
    app.js("(el('model').value='unsaved',true)")
    app.click("#auto-update")
    app.check("!el('auto-update').disabled && !el('auto-update').checked")
    app.js("(window.browser.getSettings().then(s=>window.savedPrefs=s),true)")
    app.check("window.savedPrefs?.autoCheckUpdates===false && window.savedPrefs.model===''")
    assert app.js("el('model').value==='unsaved'")
    # Opting in during a session takes effect at the next launch. A second
    # panel handshake, tab change or preference save must not start a check.
    app.js("(()=>{el('update-status').textContent='';window.extraStarts=0;"
           "window.browser.onUpdateStartup(()=>window.extraStarts++);return true})()")
    app.click("#auto-update")
    app.check("!el('auto-update').disabled && el('auto-update').checked")
    app.click("[data-tab=task]")
    app.click("[data-tab=settings]")
    app.js("(window.browser.ready().then(()=>window.readyAgain=true),true)")
    app.check("window.readyAgain===true")
    time.sleep(2.3)
    assert app.js("window.extraStarts===0 && el('update-status').textContent===''")
    assert app.js("window.extraChecks===0", "toolbar")
    assert app.js("el('model').value==='unsaved'")
    app.click("#auto-update")
    app.check("!el('auto-update').disabled && !el('auto-update').checked")
    app.js("(el('model').value='',el('update-status').textContent='',true)")
    app.click("#check-update")
    app.check("el('update-status').textContent.includes('9.8.7')")
    app.check("window.extraChecks===1", "toolbar")
    app.click("#advanced summary")
    app.check("el('advanced').open")


class Site:
    def __init__(self):
        self.hits = []
        self.requests = []
        self.block_primary = False
        self.delay = 0.04
        self.documents = {}
        owner = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def handle_one_request(self):
                # WebKit may close a speculative connection on quit before
                # sending a request. Surface every reset during a real request.
                self.raw_requestline = b""
                try:
                    super().handle_one_request()
                except ConnectionResetError:
                    if self.raw_requestline:
                        raise
                    self.close_connection = True

            def send(self, body, content_type="text/html; charset=utf-8", status=200, headers=None):
                if isinstance(body, str):
                    body = body.encode()
                try:
                    self.send_response(status)
                    self.send_header("Content-Type", content_type)
                    self.send_header("Content-Length", str(len(body)))
                    self.send_header("Cache-Control", "no-store")
                    for key, value in (headers or {}).items():
                        self.send_header(key, value)
                    self.end_headers()
                    self.wfile.write(body)
                except (ConnectionError, OSError):
                    pass

            def do_GET(self):
                path = urlsplit(self.path).path
                owner.hits.append(path)
                if path in owner.documents:
                    return owner.documents[path](self)
                if path == "/favicon.svg":
                    return self.send('<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><circle r="12" cx="12" cy="12" fill="blue"/></svg>', "image/svg+xml")
                if path == "/slow":
                    time.sleep(4)
                if path in ("/a", "/b", "/frame", "/nested"):
                    label = {"/a": "甲站", "/b": "乙站", "/frame": "子框架", "/nested": "内层框架"}[path]
                    page = FEED.replace("__TITLE__",label).replace("__LABEL__", dump(label))
                    if path == "/frame":
                        page = page.replace("</body>", '<iframe src="/nested"></iframe></body>')
                    return self.send(page)
                if path == "/login":
                    return self.send('<title>Temporary profile</title><script>localStorage.testValue="verified"</script>',
                                     headers={"Set-Cookie":"qa_test=isolated; Max-Age=600; Path=/; HttpOnly; SameSite=Lax"})
                if path == "/verify":
                    state = "signed" if "qa_test=isolated" in self.headers.get("Cookie", "") else "missing"
                    return self.send('<title>'+state+'</title><p id="session">'+state+'</p>')
                self.send('<meta charset="utf-8"><title>文档示例 '+path+'</title><p>隔离测试页面正文 '+path+'</p>')

            def do_POST(self):
                if self.path in owner.documents:
                    return owner.documents[self.path](self)
                body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))))
                responses = self.path.endswith("/responses")
                message = body["input" if responses else "messages"][-1]["content"]
                probe = "连接和 JSON 输出测试" in message
                matches = re.findall(r"(?m)^(\d+)\. (.*)$",message)
                owner.requests.append({"path":self.path,"kind":"probe" if probe else "filter","items":len(matches),
                                       "model":body["model"], "auth":self.headers.get("Authorization","").startswith("Bearer qa-")})
                time.sleep(owner.delay)
                if not probe and owner.block_primary and not responses:
                    return self.send("{}", "application/json", 503)
                data = {"ok": True} if probe else {"articles":[
                    {"index":int(idx),"title":"已筛 "+label[:48],"summary":"入选 "+label,
                     "source":"本地资料","match":"命中隔离条件"} for idx,label in matches if "忽略项" not in label
                ]}
                text = dump(data)
                reply = ({"output":[{"type":"message","content":[{"type":"output_text","text":text}]}]} if responses
                         else {"choices":[{"message":{"content":text}}]})
                self.send(dump(reply), "application/json")

        self.server = ThreadingHTTPServer(("127.0.0.1",0), Handler)
        self.url = "http://127.0.0.1:" + str(self.server.server_port)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()

    def fields(self):
        return {"base-url":self.url+"/v1","model":"first","api-key":"qa-temporary",
                "api-format":"chat","fallback-base-url":self.url+"/v1",
                "fallback-model":"second","fallback-api-key":"qa-temporary-backup",
                "fallback-api-format":"responses","refresh-seconds":"0","batch-size":"8"}
