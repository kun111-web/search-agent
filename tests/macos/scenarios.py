"""Rendered macOS app scenarios with only loopback traffic and synthetic keys."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import traceback
import uuid

from driver_native import APP, App, ROOT, wait

sys.path.insert(0, str(ROOT / "tests/desktop"))
from fixture import FEED, Site, check_composition, check_settings_panel


def records(folder):
    return [json.loads(line) for file in sorted(folder.glob("*.jsonl"))
            for line in file.read_text(encoding="utf-8-sig").splitlines() if line.strip()]


def check_empty(app):
    cfg = app.api("getSettings")
    assert not any(cfg[key] for key in ("apiKey", "model", "baseUrl", "hasKey", "fallbackApiKey",
                                       "fallbackBaseUrl", "fallbackModel", "hasFallbackKey", "defaultSites"))
    assert not app.api("getDefaultSites")
    assert app.api("migrationReport")["status"] == "fresh"


def configure(app, site):
    app.click("[data-tab=settings]")
    app.check("el('batch-size').value==='8'")
    check_settings_panel(app)
    data = dict(baseUrl=site.url + "/v1", model="first", apiFormat="chat",
                fallbackBaseUrl=site.url + "/v1/responses", fallbackModel="second", fallbackApiFormat="responses",
                apiKey="qa-" + uuid.uuid4().hex, fallbackApiKey="qa-" + uuid.uuid4().hex)
    file = app.dir / "import.json"
    file.write_text(json.dumps(data))
    app.call("file", file.name)
    assert app.api("importApi", "file")["cancelled"]
    assert not app.api("getSettings")["hasKey"]
    file.unlink()
    legacy = app.dir / "import.ps1"
    legacy.write_text("throw 'Never execute this file'\n$config = @'\n" + json.dumps(data) + "\n'@\n")
    app.call("file", legacy.name)
    app.call("accept")
    app.click("#import-api")
    app.check("el('import-hint').textContent.includes('已导入并保存')")
    legacy.unlink()
    assert app.state()["prompts"] == 2 and not site.requests
    assert app.api("installUpdate")["cancelled"]
    assert app.state()["prompts"] == 3 and not site.requests
    visible = app.api("getSettings")
    assert visible["hasKey"] and visible["hasFallbackKey"] and not visible["apiKey"] and not visible["fallbackApiKey"]
    encrypted = json.loads((app.profile / "agent-settings.json").read_bytes())
    assert all(encrypted[key].startswith("enc:keychain:v1:") for key in ("apiKey", "fallbackApiKey"))
    assert app.js("!el('api-key').value&&!el('fallback-api-key').value&&el('api-key').placeholder.includes('已保存')")
    app.js("el('refresh-seconds').value='0'")
    app.click("#test-settings")
    app.check("el('settings-hint').textContent.split('JSON 校验通过').length===3")
    assert {r["path"] for r in site.requests} == {"/v1/chat/completions", "/v1/responses"}
    assert all(r["auth"] and r["kind"] == "probe" for r in site.requests)
    app.click("[data-tab=task]")
    print("PASS cancelled JSON import, accepted data-only legacy import, masked Keychain and both mock protocols")
    return data["apiKey"], data["fallbackApiKey"]


def private_files(app, secrets):
    for folder in (app.profile, app.dir / "Search Agent Backups"):
        for path in folder.rglob("*"):
            if path.is_file():
                content = path.read_bytes()
                assert all(key.encode() not in content for key in secrets)


def browser(temp, site):
    with App(temp) as app:
        initial = app.state()
        assert len(initial["tabs"]) == 1 and not initial["collectorOpen"]
        check_empty(app)
        assert not site.requests
        # A valid local origin still needs the right role, main frame and arguments.
        # The toolbar is never authorized to change settings or delete archives.
        for channel, args in [("settings:save", [{"model":"blocked"}]), ("archive:clear", []),
                              ("updates:check", []), ("updates:install", ["https://example.invalid"]),
                              ("tabs:create", [1,2]), ("engine:reset", [])]:
            request = json.dumps(dict(id=900001, channel=channel, args=args))
            app.js("window.webkit.messageHandlers.workbench.postMessage(" + json.dumps(request) + ")", "toolbar")
        check_empty(app)
        assert len(app.state()["tabs"]) == 1 and app.state()["prompts"] == 0
        other = subprocess.run(app.args, env=app.env, input=b"", capture_output=True, timeout=20)
        assert other.returncode == 53 and b'"fatal":true' in other.stdout
        app.call("red")
        wait(lambda: not app.state()["shown"], "idle red close")
        app.call("reopen")
        wait(lambda: app.state()["shown"], "Dock reopen")
        check_composition(app, site, initial["activeTabId"])
        app.call("menu", "settings")
        app.check("!el('panel-settings').hidden")
        assert app.state()["collectorOpen"]
        app.click("[data-tab=task]")
        app.call("menu", "collector:toggle")
        assert not app.state()["collectorOpen"]
        app.call("menu", "nav:address")
        app.check("document.activeElement===document.querySelector('#url')", "toolbar")
        first = app.tab(site.url + "/a")
        isolated = "typeof window.browser==='undefined' && !window.webkit?.messageHandlers?.workbench && " \
                   "!window.webkit?.messageHandlers?.readableFrame && !window.__receiveNative"
        assert app.js(isolated, first)
        def loaded(path, action, hits=1):
            def complete():
                state = app.state()
                return (state["displayUrl"] == site.url + path and not state["loading"]
                        and state["documentReady"] and not state["webLoading"]
                        and site.hits.count(path) >= hits
                        and app.js("document.readyState==='complete'&&location.pathname===" + json.dumps(path), first))
            try:
                wait(complete, action)
            except AssertionError:
                state = app.state()
                print("History check", action, "hits", site.hits.count(path), "expected", hits,
                      {k:state[k] for k in ("loading","documentReady","webLoading","epoch","canGoBack","canGoForward")})
                raise

        app.click("#jump", first)
        loaded("/more", "link navigation")
        app.call("menu", "nav:back")
        loaded("/a", "back")
        app.call("menu", "nav:forward")
        loaded("/more", "forward")
        expected = site.hits.count("/more") + 1
        app.call("menu", "nav:reload")
        loaded("/more", "reload", expected)
        app.api("zoomIn", name="toolbar")
        assert app.state()["zoom"] > 1
        app.api("resetZoom", name="toolbar")
        assert app.state()["zoom"] == 1
        app.call("menu", "nav:home")
        wait(lambda: not app.state()["displayUrl"] and not app.state()["loading"], "home")
        app.tab(site.url + "/a")
        app.api("collect", name="toolbar")
        app.check("el('snapshot-links').children.length===2")
        app.click("#copy-snapshot")
        wait(lambda: "首批" in app.state()["clipboard"], "snapshot copy")
        app.click("#popup", first)
        wait(lambda: app.state()["displayUrl"].endswith("/popup") and not app.state()["loading"], "popup")
        assert len(app.state()["tabs"]) == 2 and app.js(isolated, app.state()["activeTabId"])
        app.call("menu", "tabs:close")
        assert app.state()["activeTabId"] == first
        app.tab(site.url + "/login")
        assert app.js("localStorage.testValue", first) == "verified"
        app.tab(site.url + "/verify")
        assert app.js("document.title", first) == "signed"
        second = app.tab(site.url + "/b", True)
        app.call("menu", "tabs:previous")
        assert app.state()["activeTabId"] == first
        app.call("menu", "tabs:next")
        assert app.state()["activeTabId"] == second
        app.api("activateTab", first, name="toolbar")
        sites = [{"url":site.url + "/" + name, "label":name} for name in ("default1","default2")]
        assert app.api("saveSettings", {"defaultSites":sites})["defaultSites"] == sites
        assert not site.requests
    with App(temp) as app:
        wait(lambda: app.state()["displayUrl"].endswith("/verify") and not app.state()["loading"], "session restore")
        current = app.state()
        assert current["collectorOpen"] and len(current["tabs"]) == 2
        assert app.js("document.title==='signed'&&localStorage.testValue==='verified'", current["activeTabId"])
        assert not any(path.startswith("/default") for path in site.hits)
        for tab in current["tabs"]:
            app.api("closeTab", tab["id"], name="toolbar")
        wait(lambda: not app.state()["displayUrl"] and not app.state()["loading"], "empty session")
    with App(temp) as app:
        wait(lambda: len(app.state()["tabs"]) == 2 and "/default2" in site.hits, "two default sites")
        assert not site.requests
    print("PASS tabs, navigation, snapshot, isolation, lock, login and default site priority")


def dual(app, site):
    a = app.tab(site.url + "/a?extra")
    assert app.js("(()=>{const w=document.querySelector('#frame').contentWindow;"
                  "return !w.browser&&!w.webkit?.messageHandlers?.workbench&&!w.webkit?.messageHandlers?.readableFrame})()", a)
    b = app.tab(site.url + "/b?shadow", True)
    app.check("document.querySelectorAll('#tab-picks input').length===2")
    assert app.js("(()=>{document.querySelectorAll('#tab-picks input:not(:checked)').forEach(o=>o.click());"
                  "return picked.size})()") == 2
    app.js("el('task').value='保留两站的有效记录'")
    app.click("#start")
    app.check("rawTotal===12")
    assert not any(r["kind"] == "filter" for r in site.requests)
    app.click("#agent-start")
    app.check("screenedCount===12&&document.querySelectorAll('#articles article').length===12")
    wait(lambda: len(records(app.profile / "archive")) == 12, "initial archive")
    initial = records(app.profile / "archive")
    assert all(r["title"].startswith("已筛") and r["requirement"] == "保留两站的有效记录" for r in initial)
    for label in ("甲站", "子框架", "内层框架", "乙站"):
        assert sum(label in r["raw"] for r in initial) == 3
    times = app.js("Array.from(document.querySelector('#shadow').shadowRoot.querySelectorAll('time'),"
                   "e=>Date.parse(e.dateTime))", b)
    assert sorted(times) == sorted(r["ts"] for r in initial if "乙站" in r["raw"])
    print("PASS 12 records from two tabs, Shadow DOM and nested frames across origins")
    return a, b


def schedule(app, tabs, stage):
    for tab in tabs:
        assert app.js("(()=>{setTimeout(()=>addItem('" + stage + "'),1250);return true})()", tab)


def flow(temp, site):
    with App(temp) as app:
        app.click("#toggle-collector", "toolbar")
        wait(lambda: app.state()["collectorOpen"], "open sidebar")
        check_empty(app)
        keys = configure(app, site)
        app.sample("idle")
        a, b = dual(app, site)
        schedule(app, [a,b], "采集中")
        app.sample("dual")
        app.check("screenedCount===14")
        width = app.state()["width"]
        app.click("#collapse-collector")
        wait(lambda: not app.state()["collectorOpen"] and app.state()["width"] > width, "collapse")
        third = app.tab(site.url + "/idle", True)
        site.block_primary = True
        schedule(app, [a,b], "双后台")
        app.sample("hidden-tabs")
        app.check("rawTotal===16&&screenedCount===16")
        assert app.state()["activeTabId"] == third
        assert any(r["model"] == "second" and r["kind"] == "filter" for r in site.requests)
        app.call("menu", "collector:toggle")
        app.check("el('articles').textContent.includes('双后台')")
        assert app.state()["width"] == width
        app.call("mini")
        wait(lambda: app.state()["mini"], "minimized")
        schedule(app, [a,b], "最小化")
        app.sample("minimized")
        app.check("screenedCount===18")
        app.call("reopen")
        wait(lambda: not app.state()["mini"], "restore minimized")
        app.click("#minimize-orb")
        wait(lambda: app.state()["orb"] and not app.state()["shown"], "orb")
        assert app.state()["above"]
        app.check("cards.length===18&&badge.textContent==='18'", "orb")
        schedule(app, [a,b], "悬浮状态")
        app.sample("orb")
        app.check("cards.length===20", "orb")
        app.check("rawTotal===20&&screenedCount===20")
        app.click("#expand", "orb")
        app.check("document.querySelectorAll('.card').length===20&&document.querySelectorAll('.group').length===2", "orb")
        app.click("#font-up", "orb")
        app.check("document.body.style.getPropertyValue('--font-scale')==='1.15'", "orb")
        app.click(".card-copy", "orb")
        wait(lambda: "已筛" in app.state()["clipboard"], "copy card")
        app.click("#mark-read", "orb")
        app.check("cards.length===0", "orb")
        app.js("(()=>{window.orb.restore();return true})()", "orb")
        wait(lambda: app.state()["shown"] and not app.state()["orb"], "restore")
        app.call("red")
        wait(lambda: app.state()["orb"], "close while collecting")
        app.call("reopen")
        wait(lambda: app.state()["shown"], "reactivate")
        app.click("#agent-stop")
        app.check("!agentOn&&collectRunning")
        assert app.js("addItem('暂停筛选')", a)
        app.check("rawTotal===21")
        app.click("#agent-start")
        app.check("agentOn&&screenedCount===21")
        app.api("closeTab", a, name="toolbar")
        assert app.js("addItem('仅乙站')", b)
        app.check("rawTotal===22&&screenedCount===22")
        app.call("menu", "collect:stop")
        app.check("!collectRunning")
        app.call("menu", "filter:stop")
        app.check("!agentOn")
        assert all(row["auth"] for row in site.requests)
        assert app.api("getCacheStats")["size"] >= 22
        wait(lambda: len(records(app.profile / "archive")) >= 22, "final archive")
        assert len(records(app.profile / "pool")) == 22
        private_files(app, keys)
        print("PASS hidden timers, sidebar, orb, clipboard, 503 fallback, rescreen, independent source close")
        requests = len(site.requests)
    with App(temp) as app:
        assert app.state()["prefs"]["fontScale"] == 1.15 and app.state()["collectorOpen"]
        assert app.api("getCacheStats")["size"] >= 22
        assert app.api("getSettings")["hasKey"] and app.api("getSettings")["hasFallbackKey"]
        assert app.api("getSettings")["autoCheckUpdates"] is False
        assert app.js("el('update-status').textContent==='' && el('install-update').hidden")
        assert app.js("document.getElementById('new-release').hidden", "toolbar")
        assert len(site.requests) == requests
    print("PASS restart, cache and keychain persisted, no automatic requests")


def storage(temp, site):
    with App(temp) as app:
        app.call("menu", "collector:toggle")
        check_empty(app)
        tab = app.tab(site.url + "/a")
        assert app.api("startCollect", "原文", [tab])["ok"]
        app.check("rawTotal===3")
        app.api("stopCollect")
        app.api("startFilter", "原文")
        app.check("document.querySelectorAll('#articles article').length===3")
        wait(lambda: len(records(app.profile / "archive")) == 3, "passthrough archive")
        assert app.api("getAgentState")["passthrough"] and not site.requests
        app.api("stopFilter")
        day = app.api("getArchiveDays")[0]["date"]
        page = app.api("getArchiveDay", day, 0, 2)
        assert len(page["items"]) == 2 and page["hasMore"] and page["total"] == 3
        assert len(app.api("getArchiveDay", day, 2, 2)["items"]) == 1
        keys = configure(app, site)
        for ext in ("md", "csv", "json"):
            dest = temp / ("results." + ext)
            app.call("file", dest.name)
            app.api("exportArchive", day if ext == "csv" else None)
            content = dest.read_text(encoding="utf-8-sig")
            assert "首批" in content and all(key not in content for key in keys)
            if ext == "json":
                assert json.loads(content)
        app.api("openData")
        app.api("openBackups")
        backup = app.api("backup")
        assert backup["archiveCount"] == 3
        assert app.api("clearArchive")["cancelled"]
        assert app.api("getArchiveDays")[0]["count"] == 3
        app.call("accept")
        assert app.api("removeArchiveItem", day, page["items"][0]["id"])["remaining"] == 2
        app.call("accept")
        assert app.api("removeArchiveDay", day)["ok"]
        assert not app.api("getArchiveDays")
        app.call("accept")
        assert app.api("clearCache")["ok"]
        app.call("accept")
        assert not app.api("saveSettings", {"clearApiKey":True, "clearFallbackApiKey":True})["hasKey"]
        assert not app.api("getSettings")["hasFallbackKey"]
        app.call("accept")
        assert app.api("clearArchive")["cleared"]
        assert app.api("restore", backup["id"])["cancelled"]
        app.call("accept")
        requests = len(site.requests)
        app.js("(()=>{setTimeout(()=>window.browser.restore(" + json.dumps(backup["id"]) + "),150);return true})()")
        app.ended()
    with App(temp) as app:
        status = app.api("dataStatus")
        assert status["archiveCount"] == 3 and len(status["backups"]) >= 2
        cfg = app.api("getSettings")
        assert cfg["hasKey"] and cfg["hasFallbackKey"] and not cfg["apiKey"]
        assert len(site.requests) == requests
        private_files(app, keys)
    print("PASS passthrough, paging, exports, deletes, backup, key clear, protective backup and restore")


def navigation(temp, site):
    def later(request):
        time.sleep(1.1)
        request.send('<meta charset="utf-8"><title>慢页面</title><p>只属于新文档的正文</p>')
    site.documents["/wait"] = later
    body = "长篇正文甲乙丙丁" * 3700 + "正文末尾独立标识"
    site.documents["/article"] = lambda req: req.send("<title>长文</title><main><p>" + body + "</p></main>")
    with App(temp) as app:
        def slow():
            app.js("(()=>{document.querySelector('#url').value=" + json.dumps(site.url + "/wait") +
                   ";document.querySelector('#omnibox').requestSubmit();return true})()", "toolbar")
            wait(lambda: app.state()["loading"], "provisional navigation")
            app.check("progressEl.classList.contains('navigating')&&!progressEl.hidden", "toolbar")
        app.tab(site.url + "/a")
        slow()
        app.click("#collect", "toolbar")
        app.check("el('snapshot-body').textContent.includes('只属于新文档')")
        assert site.url + "/wait" in app.js("el('snapshot-meta').textContent")
        app.tab(site.url + "/a")
        slow()
        app.js("(()=>{window.lastCapture='';window.browser.collect().then(()=>lastCapture='ok',"
               "()=>lastCapture='cancelled');return true})()", "toolbar")
        app.tab(site.url + "/b")
        app.check("lastCapture==='cancelled'", "toolbar")
        assert app.js("el('snapshot-body').textContent.includes('只属于新文档')")
        tab = app.tab(site.url + "/article")
        app.click("#collect", "toolbar")
        app.check("el('snapshot-body').textContent.length===6000")
        app.click("#copy-snapshot")
        wait(lambda: app.state()["clipboard"] == body, "full text copy")
        assert app.api("startCollect", "原文", [tab])["ok"]
        app.check("rawTotal===1", seconds=35)
        app.api("startFilter", "原文")
        wait(lambda: len(records(app.profile / "archive")) == 1, "long document")
        assert records(app.profile / "pool")[0]["text"] == body
        row = records(app.profile / "archive")[0]
        assert row["raw"] == body and row["summary"] == body
        # Simulate a process interruption only in the privately launched QA app.
        app.kill()
    with App(temp) as app:
        assert app.api("dataStatus")["archiveCount"] == 1
        assert records(app.profile / "archive")[0]["raw"] == body
        assert not site.requests
    print("PASS pending snapshot, superseded load, full text and abrupt QA exit")


def redirect(temp, site):
    diverted = False

    def origin(request):
        if diverted:
            return request.send("", status=302, headers={"Location":"/signin"})
        request.send(FEED.replace("__TITLE__", "原页面").replace("__LABEL__", json.dumps("原页面")))
    site.documents["/origin"] = origin
    site.documents["/signin"] = lambda req: req.send(
        FEED.replace("__TITLE__", "登录提示").replace("__LABEL__", json.dumps("严禁入库")))
    with App(temp) as app:
        a = app.tab(site.url + "/origin")
        b = app.tab(site.url + "/b", True)
        app.call("menu", "collector:toggle")
        assert app.api("startCollect", "原文", [a,b])["ok"]
        app.check("rawTotal===6")
        diverted = True
        app.js("setTimeout(()=>location.assign('/signin'),50)", a)
        app.check("steps.some(e=>e.result.includes('暂停读取'))")
        assert app.js("document.title", a) == "登录提示"
        assert app.js("addItem('第二来源继续采集')", b)
        app.check("rawTotal===7")
        app.api("startFilter", "原文")
        wait(lambda: len(records(app.profile / "archive")) == 7, "second source active")
        time.sleep(3)
        assert site.hits.count("/origin") == 2 and app.js("rawTotal===7")
        diverted = False
        app.js("setTimeout(()=>location.assign('/origin'),50)", a)
        wait(lambda: site.hits.count("/origin") == 3 and not app.state()["tabs"][0]["loading"], "reconnect")
        app.check("document.title==='原页面'", a)
        assert app.js("addItem('重新进入原文')", a)
        app.check("rawTotal===8")
        wait(lambda: len(records(app.profile / "archive")) == 8, "reconnected archive")
        for where in ("archive","pool"):
            rows = records(app.profile / where)
            content = json.dumps(rows, ensure_ascii=False)
            assert len(rows) == 8 and "严禁入库" not in content
            assert "第二来源继续采集" in content and "重新进入原文" in content
    print("PASS 302 sign-in, bounded return attempt, unaffected second source and reconnect")


def refresh(temp, site):
    feed = FEED.replace("__TITLE__", "更新页").replace("__LABEL__", json.dumps("更新页"))
    refresh_page = feed.replace("</body>", "<button id=refresh onclick=\"addItem('刷新获得')\">刷新</button></body>")
    site.documents["/stream"] = lambda req: req.send(refresh_page)
    with App(temp) as app:
        tab = app.tab(site.url + "/stream")
        app.call("menu", "collector:toggle")
        app.api("saveSettings", {"refreshSeconds":2})
        assert app.api("startCollect", "更新", [tab])["ok"]
        app.check("rawTotal===4", seconds=30)
        assert site.hits.count("/stream") == 1
        assert app.js("(()=>{history.pushState(null,'','?stream=2');addItem('路由更新');"
                      "addItem('路由更新');return true})()", tab)
        app.check("rawTotal===5")
        app.api("stopCollect")
        app.check("!collectRunning")
        assert app.js("addItem('已停止')", tab)
        app.api("startFilter", "更新")
        wait(lambda: len(records(app.profile / "archive")) == 5, "SPA archive")
        rows = json.dumps(records(app.profile / "pool"), ensure_ascii=False)
        assert "已停止" not in rows and "刷新获得" in rows and "路由更新" in rows
        assert len(records(app.profile / "pool")) == 5
    print("PASS active refresh, SPA route, duplicate removal and stop")


def run_case(case):
    with tempfile.TemporaryDirectory(prefix="native-test-") as path, Site() as site, Site() as other:
        temp = Path(path).resolve()
        (temp / "id").write_text(str(uuid.uuid4()).upper())
        keys = temp / "keys"
        keys.mkdir(mode=0o700)
        child = FEED.replace("__TITLE__", "子框架").replace("__LABEL__", json.dumps("子框架"))
        page = child.replace("</body>", '<iframe src="' + other.url + '/nested"></iframe></body>')
        site.documents["/frame"] = lambda request: request.send(page)
        try:
            case(temp, site)
        finally:
            try:
                if list(keys.glob("search-agent.keychain*")):
                    subprocess.run(["security", "delete-keychain", keys / "search-agent.keychain"],
                                   check=True, timeout=15)
            finally:
                env = dict(os.environ, TMPDIR=str(temp.parent) + "/", SEARCH_AGENT_QA_KEYCHAIN_DIR=str(keys),
                           SEARCH_AGENT_QA_CLEANUP="1")
                subprocess.run([APP, temp, (temp / "id").read_text()], env=env, check=True,
                               timeout=35, stderr=subprocess.DEVNULL)


if __name__ == "__main__":
    cases = {fn.__name__:fn for fn in (browser, flow, storage, navigation, redirect, refresh)}
    parser = argparse.ArgumentParser()
    parser.add_argument("cases", nargs="*")
    args = parser.parse_args()
    errors = 0
    for name in args.cases or cases:
        print("Running", name, flush=True)
        try:
            run_case(cases[name])
        except Exception:
            errors += 1
            traceback.print_exc()
    sys.exit(int(errors > 0))
