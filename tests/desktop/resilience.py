"""Real WebView2 failures and navigation races, on isolated loopback tabs only."""
import json
import time
from driver import Driver, dump, wait
from fixture import FEED


def entries(folder):
    return [json.loads(v) for file in folder.glob("*.jsonl")
            for v in file.read_text(encoding="utf-8-sig").splitlines() if v.strip()]


def native_export(app):
    """Exercise the actual Win32 menu on this private desktop, without physical input."""
    import ctypes
    from ctypes import wintypes as w
    from concurrent.futures import ThreadPoolExecutor
    from pypdf import PdfReader
    import win32con as c
    import win32gui as gui
    import win32process
    from setup_ui import message

    assert app.info()["offInput"] and app.process.desktop.name == "SearchAgent-"+app.path.name
    user = ctypes.WinDLL("user32",use_last_error=True)
    user.GetMenuStringW.argtypes = [w.HMENU,w.UINT,w.LPWSTR,ctypes.c_int,w.UINT]
    user.GetMenuState.argtypes = [w.HMENU,w.UINT,w.UINT]
    user.GetMenuItemCount.argtypes = [w.HMENU]
    def window(kind):
        for hwnd in app.process.desktop.handle.EnumDesktopWindows():
            if (gui.IsWindowVisible(hwnd) and win32process.GetWindowThreadProcessId(hwnd)[1]==app.process.pid
                    and gui.GetClassName(hwnd)==kind):
                return hwnd
    host = window("SearchAgent.Rust.QA")
    assert host
    def choose():
        menu = wait(lambda:window("#32768"),"原生文件菜单未出现",timeout=7)
        try:
            handle = message(menu,0x1e1)  # MN_GETHMENU
            assert user.GetMenuItemCount(handle)==4
            labels = []
            for i in range(4):
                label = ctypes.create_unicode_buffer(100)
                user.GetMenuStringW(handle,i,label,len(label),c.MF_BYPOSITION)
                labels.append(label.value)
            assert labels==["在 Edge 中打开当前 PDF","将当前网页保存为 PDF 并在 Edge 打开","","打开下载文件夹"]
            def flags(i):
                return user.GetMenuState(handle,i,c.MF_BYPOSITION)
            assert flags(0)&c.MF_GRAYED and not flags(1)&3 and not flags(3)&3
            def key(v):
                assert window("SearchAgent.Rust.QA")==host
                gui.PostMessage(host,c.WM_KEYDOWN,v,1)
                gui.PostMessage(host,c.WM_KEYUP,v,0xc0000001)
            for _ in range(4):
                if flags(1)&c.MF_HILITE:
                    break
                before = [flags(i) for i in range(4)]
                key(c.VK_DOWN)
                wait(lambda:before!=[flags(i) for i in range(4)],"菜单未移动",timeout=1)
            assert flags(1)&c.MF_HILITE
            key(c.VK_RETURN)
            wait(lambda:not window("#32768"),"菜单未收起",timeout=2)
            return labels[1]
        finally:
            if window("#32768") and window("SearchAgent.Rust.QA")==host:
                gui.PostMessage(host,c.WM_CANCELMODE,0,0)

    with ThreadPoolExecutor(max_workers=1) as pool:
        choice = pool.submit(choose)
        app.point("#files","toolbar")
        label = choice.result()
    _,uri = wait(lambda:app.info()["edgeOpen"],"菜单操作未导出 PDF")
    pdf, = app.downloads.glob("*.pdf")
    assert pdf.as_uri()==uri and PdfReader(pdf).pages
    return {"command":label,"pdfBytes":pdf.stat().st_size}


def native(site,path):
    with Driver(path,desktop=True) as app:
        initial=app.info()
        assert initial["mainShown"] and not initial["floatShown"] and initial["offInput"]
        app.tab(site.url+"/a")
        app.point("#toggle-collector","toolbar")
        app.point("#start","collector")
        app.check("rawTotal===3")
        app.point("#agent-start","collector")
        app.check("document.querySelectorAll('#articles article').length===3")
        app.point("#minimize-orb","collector")
        wait(lambda: app.info()["floatShown"] and not app.info()["mainShown"],"悬浮球未显示")
        orb=app.info()["orb"]
        assert orb["top"] and orb["noActivate"] and orb["dpi"]>=1
        x,y=orb["ball"]
        app.call("cursor",x=x-40,y=y-20)
        assert app.info()["orb"]["transparent"]
        app.call("cursor",x=x+int(32*orb["dpi"]),y=y+int(32*orb["dpi"]))
        assert not app.info()["orb"]["transparent"]
        app.point("#expand","orb")
        app.check("document.querySelectorAll('.card').length===3","orb")
        app.point(".card-copy","orb")
        wait(lambda:"甲站" in app.info()["copied"],"复制未到隔离接收端")
        assert app.info()["nativeCopies"]==0
        assert app.js("addItem('原生悬浮球读写验证')","page")
        app.check("cards.length===4","orb")
        app.shot("orb","native-orb")
        app.point("#ball","orb")
        wait(lambda:app.info()["mainShown"] and not app.info()["floatShown"],"点击球未恢复")
        app.point("#minimize-orb","collector")
        wait(lambda:app.info()["floatShown"],"第二次未显示")
        app.call("close-window",target="orb")
        wait(lambda:app.info()["mainShown"] and not app.info()["floatShown"],"WM_CLOSE 未恢复主窗")
        export=native_export(app)
        assert not any(app.errors().values()),app.errors()
        app.call("close-window")
        app.stopped()
        assert len(entries(app.user/"archive"))==4
        return {"checks":["off-input desktop","native HWND visibility","topmost/noactivate",
                          "input hit style","WebView click restore","WM_CLOSE orb/main","flush on exit"],
                "scale":orb["dpi"],"clipboard":"isolated sink","archived":4,"nativeFileMenu":export}


def navigation(site, path):
    def later(req):
        time.sleep(0.9)
        req.send('<title>慢页面</title><p>只属于新文档的正文</p>')
    site.documents["/wait"] = later
    with Driver(path) as app:
        app.tab(site.url + "/a")
        def slow():
            app.fill({"url": site.url + "/wait"}, "toolbar")
            app.js("document.querySelector('#omnibox').requestSubmit()", "toolbar")
            wait(lambda: app.info()["loading"], "未进入慢加载")
            app.check("progressEl.classList.contains('navigating')&&!progressEl.hidden","toolbar")
        slow()
        app.click("#collect", "toolbar")
        time.sleep(.15)
        assert app.js("el('snapshot').hidden")
        app.check("el('snapshot-body').textContent.includes('只属于新文档')")
        assert "甲站" not in app.js("el('snapshot-body').textContent")
        assert site.url + "/wait" in app.js("el('snapshot-meta').textContent")
        app.tab(site.url + "/a")
        slow()
        app.js("window.lastCapture='';window.browser.collect().then(()=>lastCapture='ok',e=>lastCapture=e.message);true","toolbar")
        app.tab(site.url + "/b")
        app.check("lastCapture.includes('重新采集')","toolbar")
        assert app.js("el('snapshot-body').textContent.includes('只属于新文档')")
        assert not any(app.errors().values()), app.errors()
    return {"checks":["slow pending","new body and URL match","superseded navigation rejected"]}


def redirect(site, path):
    diverted = False
    def origin(req):
        if diverted:
            return req.send("", status=302, headers={"Location":"/signin"})
        req.send(FEED.replace("__TITLE__", "原页面").replace("__LABEL__",dump("原页面")))
    def signin(req):
        req.send(FEED.replace("__TITLE__", "登录提示").replace("__LABEL__",dump("严禁入库")))
    site.documents.update({"/origin": origin, "/signin": signin})
    with Driver(path) as app:
        first=app.tab(site.url+"/origin")
        second=app.tab(site.url+"/b",new=True)
        app.click("#toggle-collector","toolbar")
        app.check("document.querySelectorAll('#tab-picks input').length===2")
        app.js("document.querySelectorAll('#tab-picks input:not(:checked)').forEach(i=>i.click());true")
        app.click("#start")
        app.check("rawTotal===6")
        diverted=True
        app.js("location.assign('/signin');true",first)
        app.check("steps.some(e=>e.result.includes('暂停读取'))",timeout=12)
        assert app.js("document.title",first)=="登录提示"
        assert app.js("addItem('第二来源继续采集')",second)
        app.check("rawTotal===7")
        app.click("#agent-start")
        wait(lambda: len(entries(app.user/"archive"))==7,"归档未产生")
        time.sleep(2.8)
        assert site.hits.count("/origin")==2, "登录窗口受到反复导航干扰"
        assert app.js("rawTotal===7")
        diverted=False
        app.js("location.assign('/origin');true",first)
        app.check("document.title==='原页面'",first)
        assert app.js("addItem('重新进入原文')",first)
        app.check("rawTotal===8",timeout=12)
        wait(lambda:len(entries(app.user/"archive"))==8,"重连归档")
        for where in ["archive","pool"]:
            saved=entries(app.user/where)
            assert len(saved)==8 and "严禁入库" not in dump(saved)
            assert "第二来源继续采集" in dump(saved) and "重新进入原文" in dump(saved)
        assert not any(app.errors().values()),app.errors()
    return {"checks":["302 sign-in","one return attempt","other origin live","no wrong origin","resumed"],"archived":8}


def long_article(site, path):
    body="长篇正文甲乙丙丁"*3700+"正文末尾独立标识"
    site.documents["/article"]=lambda req:req.send("<title>长文</title><main><p>"+body+"</p></main>")
    with Driver(path) as app:
        app.tab(site.url + "/article")
        app.click("#collect","toolbar")
        app.check("el('snapshot-body').textContent.length===6000")
        app.click("#copy-snapshot")
        wait(lambda: app.info()["copied"]==body, "复制正文缺尾")
        app.click("#start")
        app.check("rawTotal===1",timeout=28)
        app.click("#agent-start")
        wait(lambda:len(entries(app.user/"archive"))==1,"长文未归档")
        assert entries(app.user/"pool")[0]["text"]==body
        archive=entries(app.user/"archive")[0]
        assert archive["raw"]==body and archive["summary"]==body
        assert not any(app.errors().values()),app.errors()
    return {"utf16":len(body),"preview":6000,"complete":["copy","raw pool","archived","summary"]}


def recovery(site, path):
    with Driver(path) as app:
        tab=app.tab(site.url+"/a")
        app.click("#toggle-collector","toolbar")
        app.click("#start")
        app.check("rawTotal===3")
        app.click("#agent-start")
        wait(lambda:len(entries(app.user/"archive"))==3,"初次归档未完成")
        for count in range(1,5):
            app.call("crash-renderer",target=tab)
            wait(lambda: app.info()["tabs"][0]["recoveries"]==count,"未收到页面崩溃")
            if count<=3:
                wait(lambda: app.info()["tabs"][0]["ready"],"自动重载失败")
                app.check("!!document.querySelector('article')",tab)
        app.check("steps.some(e=>e.result.includes('手动刷新'))",timeout=10)
        assert site.hits.count("/a")==4
        assert "手动刷新" in app.info()["tabs"][0]["title"]
        app.click("#reload","toolbar")
        wait(lambda: app.info()["tabs"][0]["ready"] and site.hits.count("/a")==5,"手动恢复失败")
        assert app.js("addItem('恢复后独立条目')",tab)
        wait(lambda: len(entries(app.user/"archive"))==4,"恢复后未入库")
        assert len(entries(app.user/"pool"))==4
        assert not any(app.errors().values()), app.errors()
    # A dead trusted renderer must terminate safely in the test build. In the
    # product this path requests a single bounded restart. Relaunch explicitly.
    app=Driver(path)
    try:
        app.check("document.title==='甲站'","page")
        app.call("crash-renderer",target="collector")
        app.stopped(expected=1)
        assert "浏览器进程异常退出" in app.process.stderr.read().decode(errors="replace")
    finally:
        app._abort()
    with Driver(path) as app:
        app.check("document.title==='甲站'","page")
        app.click("[data-tab=archive]")
        app.check("document.querySelectorAll('.day-body article').length===4")
        assert app.info()["collectorOpen"]
    return {"autoRecovered":3,"fourthPaused":True,"manualResume":True,
            "trustedFailure":"isolated fail closed + explicit relaunch","archived":4}
