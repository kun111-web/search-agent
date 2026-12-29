"""End-to-end regression through WebView2 rendered controls, isolated profiles only."""
import argparse
import csv
import io
import json
import re
import subprocess
import time
from pathlib import Path

from driver import APP, Driver, NO_WINDOW, OUT, case, dump, save, sha256, wait
from fixture import Site, check_composition, check_settings_panel
from resilience import navigation, redirect, long_article, recovery, native
from files_flow import files


def records(folder):
    return [json.loads(v) for file in sorted(folder.glob("*.jsonl"))
            for v in file.read_text(encoding="utf-8-sig").splitlines() if v.strip()]


def read(file):
    return json.loads(file.read_text(encoding="utf-8-sig"))


def settings(app, site):
    app.click('[data-tab=settings]')
    app.check("el('batch-size').value==='8'")
    check_settings_panel(app)
    app.click("#install-update")
    app.check("!el('install-update').hidden && !el('check-update').disabled")
    for field in ("base-url","model","api-key","fallback-base-url","fallback-model","fallback-api-key"):
        assert app.js(f"el('{field}').value") == ""
    assert not site.requests
    app.fill(site.fields())
    app.click("#test-settings")
    app.check("el('settings-hint').textContent.split('JSON 校验通过').length===3", timeout=8)
    assert len([m for m in site.requests if m["kind"] == "probe"]) >= 2, site.requests
    assert not app.js("el('api-key').value||el('fallback-api-key').value")
    assert "已保存" in app.js("el('api-key').placeholder")
    doc = read(app.user / "agent-settings.json")
    assert doc["apiKey"].startswith("enc:") and "qa-temporary" not in dump(doc)
    app.click('[data-tab=task]')


def discover(app, site, extra=True):
    x = app.tab(site.url + ("/a?extra" if extra else "/a"))
    y = app.tab(site.url + ("/b?shadow" if extra else "/b"), new=True)
    app.check("document.querySelectorAll('#tab-picks input').length===2")
    count = app.js("document.querySelectorAll('#tab-picks input:not(:checked)').forEach(i=>i.click());picked.size")
    assert count == 2
    return x,y


def verify_clean(app):
    assert not any(app.errors().values()), app.errors()
    assert not app.info()["visible"]


def browser(site, path):
    with Driver(path) as app:
        result = dict(ready=app.ready)
        initial = app.info()
        assert len(initial["tabs"]) == 1 and not initial["collectorOpen"]
        app.check("!!document.getElementById('query')", "page")
        app.shot("page", "home")
        check_composition(app, site, "page")
        home = app.tab(site.url + "/a")
        app.check('document.querySelectorAll("#tabs img").length===1', "toolbar")
        assert app.info()["tabs"][0]["title"] == "甲站"
        assert app.info()["tabs"][0]["favicon"].startswith("data:image/png;base64,")
        app.point("#back", "toolbar")
        wait(lambda: app.info()["canGoForward"] and not app.info()["displayUrl"], "未回到主页")
        app.point("#forward", "toolbar")
        app.check("document.title==='甲站'", "page")
        app.point("#jump")
        app.check("document.title.includes('/more')", "page")
        app.call("key", key=0x25, alt=True)
        app.check("document.title==='甲站'", "page")
        app.point("#popup")
        wait(lambda: len(app.info()["tabs"]) == 2, "新窗口失败")
        app.check("document.title.includes('/popup')", "page")
        app.click('#tabs .active .close', "toolbar")
        wait(lambda: len(app.info()["tabs"]) == 1, "标签未关闭")
        app.call("key",key=0xbb,ctrl=True)
        wait(lambda: app.info()["layout"]["page"]["zoom"] > 1, "放大失败")
        app.call("key",key=0xbd,ctrl=True)
        app.call("key",key=0x30,ctrl=True)
        assert app.info()["layout"]["page"]["zoom"] == 1
        count_before = site.hits.count("/a")
        app.point("#reload","toolbar")
        wait(lambda: site.hits.count("/a") > count_before and not app.info()["loading"], "刷新失败")
        app.fill({"url":site.url+"/slow"},"toolbar")
        app.js("document.querySelector('#omnibox').requestSubmit()", "toolbar")
        wait(lambda: app.info()["loading"],"未显示加载中")
        app.click("#reload","toolbar")
        wait(lambda: not app.info()["loading"], "停止失败")
        app.tab(site.url + "/a")
        app.point("#collect","toolbar")
        app.check("!el('snapshot').hidden&&el('snapshot-body').textContent.includes('甲站')")
        app.click("#copy-snapshot")
        wait(lambda: "首批" in app.info()["copied"],"复制摘录失败")
        assert app.js("el('snapshot-links').children.length") == 2
        # The WebView2 bridge may be visible as a JavaScript object even when
        # host web messages are disabled. Verify absence of replies AND effects.
        app.js("""(()=>{
          window.replies=[];
          try{
            chrome.webview.addEventListener('message',e=>replies.push(e.data));
            for(const channel of ['settings:get','updates:check','updates:install','archive:clear','data:backup','tabs:create','orb:minimize']){
              chrome.webview.postMessage({id:123,channel,args:[]});
            }
          }catch{}
          return true
        })()""","page")
        app.js("window.open('file:///C:/');window.open('custom-protocol:external');true","page")
        time.sleep(.3)
        assert app.js("replies.length", "page") == 0
        assert len(app.info()["tabs"]) == 1 and not app.info()["orb"]["visible"]
        assert not list((app.user.parent / "Search Agent Rust Backups").glob("*/manifest.json"))
        app.js("window.location.assign('data:text/html,blocked');true","page")
        time.sleep(.2)
        assert app.info()["displayUrl"] == site.url + "/a"
        app.tab(site.url + "/login")
        assert app.js("localStorage.testValue","page") == "verified"
        app.tab(site.url + "/verify")
        assert app.js("document.title","page") == "signed"
        secondary = app.tab(site.url + "/b",new=True)
        app.click('#tabs [data-id="'+home+'"]',"toolbar")
        wait(lambda: app.info()["activeTabId"] == home, "激活标签失败")
        app.call("key",key=9,ctrl=True)
        wait(lambda: app.info()["activeTabId"] == secondary, "下一个标签失败")
        app.call("key",key=9,ctrl=True,shift=True)
        wait(lambda: app.info()["activeTabId"] == home, "上一个标签失败")
        app.shot("toolbar")
        other = subprocess.run([str(app.exe), "--qa",path.name],creationflags=NO_WINDOW,
                               stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=20)
        assert other.returncode != 0 and "正在使用" in other.stderr.decode()
        app.click("#collapse-collector")
        wait(lambda: not app.info()["collectorOpen"],"会话侧栏未收起")
        verify_clean(app)
        result["checks"] = ["home","back/forward","new/close/switch","popup","reload/stop","zoom/reset",
                            "title/icon","snapshot/links","restricted-schemes","remote-no-effects","single-instance"]
    with Driver(path) as app:
        wait(lambda: len(app.info()["tabs"]) == 2 and all(t["ready"] for t in app.info()["tabs"]), "重启未恢复两页")
        assert not app.info()["collectorOpen"]
        assert app.info()["displayUrl"] == site.url + "/verify"
        assert app.js("[document.title,localStorage.testValue]", "page") == ["signed","verified"]
        result["checks"] += ["stored-cookie","stored-localStorage","active-tab","sidebar-preference","quit-and-relaunch"]
        app.click("#home","toolbar")
        app.check("!!document.getElementById('query')", "page")
        app.call("key",key=0x57,ctrl=True)
        app.call("key",key=0x57,ctrl=True)
        wait(lambda: len(app.info()["tabs"])==1 and app.info()["tabs"][0]["isNewTab"],"关最后一页未创建新标签")
        app.call("key",key=0x41,ctrl=True,shift=True)
        app.click('[data-tab=settings]')
        app.check("el('batch-size').value==='8'")
        app.fill({"site-1":site.url+"/a","site-2":site.url+"/b"})
        app.click("#save-settings")
        app.check("el('settings-hint').textContent==='已保存。'")
        verify_clean(app)
    with Driver(path) as app:
        wait(lambda: len(app.info()["tabs"]) == 2 and all(t["ready"] for t in app.info()["tabs"]), "默认站点未加载")
        app.check("picked.size===2")
        assert app.info()["collectorOpen"]
        # A same-page route update must not replace the checkbox under the
        # pointer. A changed tab label must update without resetting the choice.
        app.js("window.oldPick=el('tab-picks').querySelector('input'); oldPick.click(); true")
        app.check("picked.size===1&&!oldPick.checked")
        app.js("history.pushState({},'',location.pathname+'#route'); true","page")
        app.check("openTabs.some(t=>t.url.endsWith('#route'))")
        assert app.js("oldPick.isConnected&&!oldPick.checked&&picked.size===1")
        app.js("document.title='新的栏目名称';true","page")
        app.check("el('tab-picks').textContent.includes('新的栏目名称')")
        assert app.js("picked.size===1&&!el('tab-picks').querySelector('input').checked")
        result["checks"].extend(["default-sites","stable picker on route change","choice after title change"])
    return result


def flow(site, path):
    report = {}
    with Driver(path) as app:
        app.point('#toggle-collector','toolbar')
        app.check('!el("panel-task").hidden')
        settings(app, site)
        left, right = discover(app,site)
        assert app.info()["tabs"][0]["layout"]["frames"] >= 2
        assert app.js("!!document.querySelector('#shadow').shadowRoot.querySelector('article')",right)
        app.fill({"task":"保留两站的有效记录"})
        app.point("#start","collector")
        app.check("rawTotal===12")
        app.check("!progressEl.hidden && getComputedStyle(progressEl).animationName==='none'", "toolbar")
        assert not [v for v in site.requests if v["kind"]=="filter"]
        app.point("#agent-start","collector")
        app.check("screenedCount===12&&document.querySelectorAll('#articles article').length===12")
        wait(lambda:len(records(app.user/"archive"))==12, "初次归档数不正确")
        initial = records(app.user/"archive")
        assert all(row["requirement"]=="保留两站的有效记录" and row["title"].startswith("已筛") for row in initial)
        assert sum("子框架" in row["raw"] for row in initial)==3
        assert sum("内层框架" in row["raw"] for row in initial)==3
        assert sum("乙站" in row["raw"] for row in initial)==3
        iso = app.js("Array.from(document.querySelector('#shadow').shadowRoot.querySelectorAll('time'),t=>Date.parse(t.dateTime))",right)
        assert len(iso)==3 and sorted(iso)==sorted(row["ts"] for row in initial if "乙站" in row["raw"])
        app.js("window.firstCard = document.querySelector('#articles article');true")
        before=app.info()["layout"]["page"]["w"]
        app.point("#collapse-collector","collector")
        wait(lambda: not app.info()["collectorOpen"],"未收起")
        after=app.info()["layout"]["page"]["w"]
        assert after > before and not app.info()["layout"]["collector"]["shown"]
        app.check("document.hidden")
        app.js("window.heldPreview = rawEl.firstElementChild;true")
        extra=app.tab(site.url+"/idle",new=True)
        site.block_primary = True
        for target in (left,right):
            assert app.js("addItem('收起侧栏后新增')",target)
        app.check("screenedCount===14")
        assert app.js("firstCard.isConnected && sources.reduce((n,s)=>n+s.total,0)===14")
        assert app.js("pendingPreviews.size===2 && heldPreview.isConnected && rawTotal===14")
        assert any(m["model"]=="second" and m["kind"]=="filter" for m in site.requests)
        assert not app.info()["collectorOpen"]
        assert app.info()["activeTabId"] == extra
        app.point("#toggle-collector","toolbar")
        app.check("el('task').value==='保留两站的有效记录'&&el('articles').textContent.includes('收起侧栏后新增')")
        app.check("!pendingPreviews.size && !heldPreview.isConnected && rawEl.textContent.includes('收起侧栏后新增')")
        assert app.js("stepsEl.children.length===8 && collectMeta.textContent.includes('14 条')")
        assert app.info()["layout"]["page"]["w"]==before
        app.click("#collapse-collector")
        for target in (left,right):
            assert app.js("addItem('快捷键展开前新增')",target)
        app.check("screenedCount===16")
        app.call("key",key=0x41,ctrl=True,shift=True)
        wait(lambda:app.info()["collectorOpen"],"快捷键未展开")
        app.check("el('task').value==='保留两站的有效记录'&&el('articles').textContent.includes('快捷键展开前新增')")
        app.js("window.scrollTo(0,0)")
        app.shot("collector","working")
        app.point("#minimize-orb","collector")
        wait(lambda: app.info()["orb"]["visible"],"悬浮球未就绪")
        app.check("cards.length===16","orb")
        assert app.js("pendingRender && !document.querySelector('.card') && badge.textContent==='16'", "orb")
        assert app.js("ring.classList.contains('running') && getComputedStyle(ring).animationName==='none'", "orb")
        inactive=app.info()
        assert all(not t["layout"]["shown"] and t["layout"]["lowMemoryTarget"] is True for t in inactive["tabs"])
        assert inactive["layout"]["collector"]["lowMemoryTarget"] is True
        assert inactive["layout"]["orb"]["lowMemoryTarget"] is False
        orb=app.info()["orb"]
        assert orb["top"] and orb["noActivate"]
        x,y=orb["ball"]
        r=int(32*orb["dpi"])
        app.call("cursor",x=x+5,y=y-8)
        assert app.info()["orb"]["transparent"]
        app.call("cursor",x=x+r,y=y+r)
        assert not app.info()["orb"]["transparent"]
        app.js("window.orb.dragStart();true","orb")
        time.sleep(.08)
        app.call("cursor",x=x+r-220,y=y+r+120)
        app.js("window.orb.dragEnd();true","orb")
        wait(lambda:app.info()["orb"]["ball"]==[x-220,y+120],"拖动未生效")
        app.click("#expand","orb")
        wait(lambda:app.info()["orb"]["expanded"],"展开失败")
        assert app.js("document.querySelectorAll('.group').length","orb") == 2
        assert app.js("document.querySelectorAll('.card').length===16 && !document.querySelector('.card.fresh')","orb")
        app.click("#font-up","orb")
        app.check("document.body.style.getPropertyValue('--font-scale')==='1.15'","orb")
        app.js("window.orb.resizeStart();true","orb")
        time.sleep(.08)
        app.call("cursor",x=x+r-295,y=y+r+150)
        app.js("window.orb.resizeEnd();true","orb")
        wait(lambda:app.info()["orb"]["prefs"]["width"]>300,"改变尺寸失败")
        prefs=app.info()["orb"]["prefs"]
        app.click(".card-copy","orb")
        wait(lambda:"已筛" in app.info()["copied"],"复制结果未到达隔离接收端")
        app.js("""(()=>{const r=document.createRange();r.selectNodeContents(document.querySelector('.card strong'));
                    const s=getSelection();s.removeAllRanges();s.addRange(r);return true})()""","orb")
        selection=app.js("getSelection().toString()","orb")
        assert selection
        scroll=app.js("panelBody.scrollTop=85; panelBody.scrollTop","orb")
        assert scroll>4
        old_ticks=[app.js("ticks",i) for i in (left,right)]
        for target in (left,right):
            assert app.js("addItem('悬浮模式新增')",target)
        app.check("cards.length===18","orb")
        assert app.js("getSelection().toString()","orb")==selection
        assert all(app.js("ticks",i)>old for i,old in zip((left,right),old_ticks))
        app.js("getSelection().removeAllRanges();true","orb")
        app.check("document.querySelectorAll('.card').length===18","orb")
        assert app.js("panelBody.scrollTop","orb")>4
        assert app.js("document.querySelectorAll('.card.fresh').length===2","orb")
        all_text=app.js("cards.map(cardText).join('\\n\\n')","orb")
        assert "悬浮模式新增" in all_text
        app.click("#copy-all","orb")
        wait(lambda: app.info()["copied"]==all_text,"全部未读复制不一致")
        app.js("panelBody.scrollTop=0;true","orb")
        app.shot("orb")
        app.click("#mark-read","orb")
        app.check("cards.length===0","orb")
        assert len(records(app.user/"archive"))==18
        app.js("addItem('下一条未读')",right)
        app.check("cards.length===1","orb")
        app.js("window.orb.restore();true","orb")
        wait(lambda:not app.info()["orb"]["visible"],"恢复失败")
        wait(lambda:app.info()["layout"]["orb"] is None,"悬浮球渲染器未释放")
        assert app.info()["layout"]["page"]["lowMemoryTarget"] is False
        assert app.info()["layout"]["collector"]["lowMemoryTarget"] is False
        app.click("#stop")
        app.check("!collectRunning&&agentOn")
        app.click("#agent-stop")
        app.check("!agentOn")
        app.check("progressEl.hidden", "toolbar")
        wait(lambda:len(records(app.user/"archive"))==19,"后台归档缺失")
        assert len(records(app.user/"pool"))==19
        assert len(set(row["id"] for row in records(app.user/"archive")))==19
        app.call("key",key=0x4d,ctrl=True,shift=True)
        wait(lambda:app.info()["orb"]["visible"],"再次打开失败")
        app.check("cards.length===1","orb")
        app.js("window.orb.restore();true","orb")
        app.click("#copy-notes")
        wait(lambda:"悬浮模式新增" in app.info()["copied"],"结果复制不完整")
        events=app.call("events")["events"]
        assert not [e for e in events if e["type"]=="error"]
        assert all(v["auth"] for v in site.requests)
        report.update(initial=len(initial),raw=19,archived=19,firstFrame=3,nestedFrame=3,shadow=3,
                      widths=[before,after],modelCalls=site.requests,preferences=prefs,
                      events={k:sum(e["type"]==k for e in events) for k in {e["type"] for e in events}},
                      checks=["two inactive tabs","toolbar panel","Ctrl+Shift+A mapping","unread","copy sink","selection","resize","restore","timers","503 fallback"])
        verify_clean(app)
    with Driver(path) as app:
        app.check("el('api-key').placeholder.includes('已保存')")
        assert app.info()["orb"]["prefs"]==prefs
        assert app.info()["collectorOpen"]
        assert len(records(app.user/"archive"))==19
        app.click('[data-tab=settings]')
        app.check("el('cache-hint').textContent.includes('19 条判定')")
        assert app.js("!el('advanced').open && !el('auto-update').checked")
        assert app.js("el('update-status').textContent==='' && el('install-update').hidden")
        assert app.js("document.getElementById('new-release').hidden", "toolbar")
        assert app.js("el('fallback-state').textContent.includes('second')")
        assert app.js("el('fallback-api-format').value==='responses'")
        assert not app.js("el('api-key').value")
        verify_clean(app)
        report["checks"].extend(["disk cache & DPAPI state after restart","deferred previews on hidden sidebar",
                                 "same card on count update","fresh cards after selection",
                                 "preserve reading position","copy all unread"])
    return report


SCENARIOS = {"browser":browser,"flow":flow,"navigation":navigation,
             "redirect":redirect,"long_article":long_article,"recovery":recovery,"files":files,"native":native}


def run(names):
    for name in names or SCENARIOS:
        dest=case(name)
        print("RUN", name, dest.name, flush=True)
        with Site() as site:
            report=SCENARIOS[name](site,dest)
        report.update(binary=sha256(APP),case=dest.name)
        save(dest/"ok.json",report)
        save(OUT/("desktop-"+name+".json"),report)
        print("PASS",name,dest.name,flush=True)


if __name__ == "__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("names",nargs="*")
    run(parser.parse_args().names)
