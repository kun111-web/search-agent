"""Document menu actions, actual browser requests and real isolated headless Edge."""
import io
import sys
import threading
import time
from pathlib import Path
from driver import Driver, OUT, wait


def office_files():
    # Optional local wheels for the developer machine. Production never invokes Python.
    sys.path.insert(0,str(OUT/"testlib"))
    from docx import Document
    from openpyxl import Workbook
    from pptx import Presentation
    from pptx.util import Inches
    docs={}
    for ext in ("docx","xlsx","pptx"):
        buf=io.BytesIO()
        if ext=="docx":
            doc=Document()
            doc.add_paragraph("临时 Word 附件")
        elif ext=="xlsx":
            doc=Workbook()
            doc.active["A1"]="临时 Excel 附件"
        else:
            doc=Presentation()
            slide=doc.slides.add_slide(doc.slide_layouts[6])
            slide.shapes.add_textbox(Inches(1), Inches(1), Inches(5), Inches(1)).text="临时演示文稿"
        doc.save(buf)
        docs[ext]=buf.getvalue()
    return docs


def edge(app, sample):
    from pypdf import PdfReader
    import psutil
    assert sample.read_bytes().startswith(b"%PDF-")
    pdf = PdfReader(sample)
    assert len(pdf.pages)>=1 and "PDF" in pdf.pages[0].extract_text()
    exe,url=app.info()["edgeOpen"]
    assert Path(exe).is_file() and Path(exe).name=="msedge.exe"
    assert url==sample.as_uri() and "?" not in url and "#" not in url
    temp=app.path/"Edge-check"
    temp.mkdir()
    # Chromium's CLI returns before the PDF plug-in has painted on some
    # Windows builds. Use the background harness and the exact Edge executable
    # and local URI selected by the native application.
    from playwright.sync_api import sync_playwright
    from PIL import Image
    capture=app.path/"edge-pdf.png"
    with sync_playwright() as pw:
        browser=pw.chromium.launch_persistent_context(
            user_data_dir=temp,executable_path=exe,headless=True,chromium_sandbox=True,
            viewport={"width":820,"height":750},
            args=["--disable-background-networking","--disable-sync","--no-first-run","--no-default-browser-check"])
        try:
            tab=browser.pages[0]
            tab.goto(url,timeout=18000,wait_until="domcontentloaded")
            assert tab.url==url
            def rendered():
                screenshot=tab.screenshot(timeout=5000)
                with Image.open(io.BytesIO(screenshot)) as image:
                    colors=image.getcolors(1000000)
                    blue=sum(n for n,(r,g,b,*_) in colors if b>160 and b>r+90 and b>g+90)
                    black=sum(n for n,(r,g,b,*_) in colors if max(r,g,b)<70)
                if blue>300 and black>180:
                    capture.write_bytes(screenshot)
                    return blue,black
            blue,black=wait(rendered,"后台 Edge 未完成本地 PDF 渲染",timeout=15,interval=.25)
        finally:
            browser.close()
    def released():
        for p in psutil.process_iter(["name"]):
            if (p.info["name"] or "").lower()=="msedge.exe":
                try:
                    if any(str(temp) in part for part in p.cmdline()):
                        return False
                except (psutil.AccessDenied,psutil.NoSuchProcess):
                    pass
        return True
    wait(released, "后台 Edge 验证进程未退出",12)
    return {"pages":len(pdf.pages),"mode":"headless Edge, dedicated profile",
            "localPDF":True,"rendered":capture.name,"blue":blue,"black":black,"noWebArguments":True}


def files(site,path):
    portal=site.url+"/docs"
    docs=office_files()
    mime={"docx":"wordprocessingml.document","xlsx":"spreadsheetml.sheet","pptx":"presentationml.presentation"}
    calls=[]
    events=[]
    content_all={}
    html="""<!doctype html><meta charset=utf-8><title>PDF 试验页</title>
    <style>body{font:18px sans-serif}a,button{display:inline-block;margin:12px;padding:8px}</style>
    <p>打印 PDF • 仅测试</p>
    <a id=inline href="/one">内联</a><a id=blank target=_blank href="/doc">新窗口</a>
    <form action=/post method=post target=_blank><input type=hidden name=test value=one><button id=submit>提交</button></form>
    <a id=redirect target=_blank href=/redirect>跳转</a><button id=later onclick="const x=window.open();setTimeout(()=>x.location.href='/delay',120)">延时</button>
    <a id=word href=/docx>Word</a><a id=excel href=/xlsx>Excel</a><a id=ppt href=/pptx>PowerPoint</a>
    <a id=login href=/login-as-pdf>登录</a><a id=denied target=_blank href=/denied.pdf>无权限</a>
    <a id=ctrl href=/ctrl>Ctrl</a><a id=blob>Blob</a>
    <button id=pdfjs onclick="fetch('/reader').then(r=>r.blob()).then(b=>{document.getElementById('blob').href=window.URL.createObjectURL(b);window.pdfReady=b.size})">查看 PDF</button>
    <a id=html href=/ordinary target=_blank>另一页</a>
    """
    site.documents["/docs"]=lambda h:h.send(html,headers={"Set-Cookie":"docs=fixture; HttpOnly; Path=/; SameSite=Lax"})
    site.documents["/ordinary"]=lambda h:h.send("<title>保留页面</title><p>这是普通内容</p>")
    def serve(h):
        p=h.path
        ok_ref=h.headers.get("Referer")==portal
        ok_cookie="docs=fixture" in h.headers.get("Cookie","")
        body = h.rfile.read(int(h.headers.get("content-length",0))) if h.command=="POST" else b""
        ok_post=p!="/post" or (h.command=="POST" and body==b"test=one")
        calls.append({"file":p,"method":h.command,"cookie":ok_cookie,"referrer":ok_ref,"form":ok_post})
        if not(ok_post and ok_cookie and ok_ref) or p=="/denied.pdf":
            return h.send("权限不足",status=403)
        if p=="/redirect":
            return h.send("",status=302,headers={"Location":"/after"})
        if p=="/login-as-pdf":
            return h.send("<html>登录后查看</html>","application/pdf",
                          headers={"Content-Disposition":'attachment; filename="login.pdf"'})
        if p[1:] in docs:
            ext=p[1:]
            return h.send(docs[ext],"application/vnd.openxmlformats-officedocument."+mime[ext],
                          headers={"Content-Disposition":'attachment; filename="review.'+ext+'"'})
        h.send(content_all["pdf"],"application/pdf",
               headers={"Content-Disposition":'inline; filename="paper.pdf"'})
    for name in ["one","doc","post","ctrl","redirect","after","delay","login-as-pdf","reader","denied.pdf",*docs]:
        site.documents["/"+name]=serve
    with Driver(path) as app:
        tab=app.tab(portal)
        def gathered(state):
            incoming=app.call("events")["files"]
            events.extend(incoming)
            return any(e["state"]==state for e in incoming)
        def receive(label,click,ext="pdf",same=True):
            before=set(app.downloads.glob("*"))
            click()
            wait(lambda:gathered("completed"),label+" 无完成通知",timeout=17)
            after=set(app.downloads.glob("*"))-before
            assert len(after)==1,(label,after)
            file=after.pop()
            assert file.suffix=="."+ext
            if same:
                assert file.read_bytes()==(content_all["pdf"] if ext=="pdf" else docs[ext])
            wait(lambda:len(app.info()["tabs"])==1 and app.info()["activeTabId"]==tab,label+" 空白标签未关闭",timeout=5)
            assert app.info()["displayUrl"]==portal,label
            assert app.info()["tabs"][0]["title"]=="PDF 试验页",label
            assert not list(app.downloads.glob(".sa-*"))
            return file
        sample=receive("打印",lambda:app.call("file",action=2),same=False)
        browser=edge(app,sample)
        content_all["pdf"]=sample.read_bytes()
        for item in ("inline","blank","submit","redirect","later","ctrl"):
            receive(item,lambda:app.point("#"+item,modifiers=2 if item=="ctrl" else 0))
        assert (app.downloads/"paper.pdf").exists()
        assert (app.downloads/"paper (5).pdf").exists()
        assert len([v for v in calls if v["file"]=="/post"])==1
        for button,ext in [("word","docx"),("excel","xlsx"),("ppt","pptx")]:
            receive(button,lambda:app.point("#"+button),ext=ext)
        app.point("#pdfjs")
        app.check("window.pdfReady>0","page")
        wait(lambda:app.info()["tabs"][0]["doc"],"站内阅读器的真实 GET 未被记录")
        receive("打开当前 PDF",lambda:app.call("file",action=1))
        receive("同页 Blob",lambda:app.point("#blob"))
        before=set(app.downloads.glob("*"))
        app.point("#login")
        wait(lambda:gathered("error"), "登录页误判")
        assert "PDF" in events[-1]["message"] and set(app.downloads.glob("*"))==before
        app.point("#denied")
        wait(lambda:gathered("error"),"权限不足未提示")
        assert set(app.downloads.glob("*"))==before
        wait(lambda:len(app.info()["tabs"])==2 and not app.info()["loading"],"403 页不可用")
        app.click('#tabs .active .close',"toolbar")
        wait(lambda:app.info()["activeTabId"]==tab,"返回原页面失败")
        app.point("#html")
        app.check("document.title==='保留页面'","page")
        assert len(app.info()["tabs"])==2 and set(app.downloads.glob("*"))==before
        assert all(c["form"] and c["referrer"] and c["cookie"] for c in calls),calls
        assert not any(app.errors().values()),app.errors()
        assert len(before)==12,len(before)
        report={"completed":len(before),"calls":calls,"notices":events,"edge":browser,
                "openedExternally":["PDF via Edge headless"],"office":"OOXML byte equality only",
                "checks":["POST once","noopener","302","delayed","Ctrl+click","same-tab blob",
                          "unchanged ordinary HTML","401/403 guard","no orphan download tabs","no overwrite"]}
    flag=threading.Event()
    def pause(h):
        h.send_response(200)
        h.send_header("Content-Type","application/pdf")
        h.send_header("Content-Length","500000")
        h.end_headers()
        h.wfile.write(b"%PDF-1.4\n"+b"x"*65000)
        flag.wait(15)
    site.documents["/partial"]=pause
    site.documents["/interruption"]=lambda h:h.send('<title>慢速下载</title><a id=go href="/partial">附件</a>')
    try:
        for mode in ["tab","exit"]:
            with Driver(path,desktop=mode=="exit") as app:
                app.tab(site.url+"/interruption")
                app.point("#go")
                wait(lambda: list(app.downloads.glob(".sa-*/*")),"未进入下载中状态")
                assert gathered("progress")
                if mode=="tab":
                    app.click("#tabs .active .close","toolbar")
                else:
                    app.call("close-window",target="main")
                time.sleep(.18)
                assert app.info()["displayUrl"]==site.url+"/interruption" and list(app.downloads.glob(".sa-*"))
                app.call("confirm",yes=True)
                if mode=="tab":
                    app.click("#tabs .active .close","toolbar")
                    wait(lambda:gathered("error"),"取消时未通知")
                    wait(lambda:set(app.downloads.glob("*"))==before,"关闭标签后残留未完成文件")
                else:
                    app.call("close-window",target="main")
                    app.stopped()
            assert set(app.downloads.glob("*"))==before
            report["checks"].append("confirmed interrupt and cleanup on "+mode)
    finally:
        flag.set()
    return report
