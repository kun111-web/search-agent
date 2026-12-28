import AppKit
import WebKit

@MainActor
extension Desktop {
    var state: Object {
        let address = active?.url ?? ""
        return ["tabs":tabs.map(\.state), "activeTabId":active?.id ?? "",
                "canGoBack":active?.web.canGoBack == true, "canGoForward":active?.web.canGoForward == true,
                "displayUrl":address,"isSecure":address.hasPrefix("https://") && active?.web.hasOnlySecureContent == true,
                "loading":active?.loading == true,"collectorOpen":sidebar,"agentRunning":orb.running]
    }

    var session: Object {
        let entries = tabs.filter { webpage($0.url) }
        let index = entries.firstIndex { $0 === active } ?? 0
        return ["tabs":entries.map { ["url":$0.url,"title":$0.title] },
                "activeIndex":index,"collectorOpen":sidebar]
    }

    @discardableResult
    func open(_ address: String = "", title: String? = nil, activate: Bool = true,
              configuration: WKWebViewConfiguration? = nil, opener: Tab? = nil) -> Tab? {
        guard !closing, tabs.count < 64 else { notice("error","标签页过多，请先关闭不用的页面。"); return nil }
        nextID += 1
        let tab = Tab(id:String(nextID),desktop:self,title:title,url:address,
                      configuration:configuration,opener:opener)
        tabs.append(tab)
        window.contentView?.addSubview(tab.web)
        if activate { active = tab }
        layout()
        if configuration == nil && !tab.load(address) { tab.home() }
        changed(true)
        return tab
    }

    func closeTab(_ tab: Tab) {
        guard let pos = tabs.firstIndex(where: { $0 === tab }) else { return }
        if downloads.busy(tab.web) {
            guard confirm("本标签页仍在下载，确认取消下载并关闭标签页？") else { return }
            downloads.cancel(tab.web)
        }
        let current = tab === active
        let opener = tab.opener
        tabs.remove(at:pos)
        tab.close()
        if tabs.isEmpty { open(); return }
        if current {
            active = tabs.first(where: { $0 === opener }) ?? tabs[min(pos,tabs.count-1)]
        }
        layout()
        changed(true)
    }

    func layout() {
        guard let root = window.contentView, toolbar != nil, collector != nil else { return }
        let width = root.bounds.width, height = max(0,root.bounds.height - 88)
        let side = min(500, max(0,width - 320))
        toolbar.web.frame = NSRect(x:0,y:height,width:width,height:88)
        collector.web.frame = NSRect(x:width-side,y:0,width:side,height:height)
        collector.web.isHidden = !sidebar
        let rect = NSRect(x:0,y:0,width:width - (sidebar ? side : 0),height:height)
        for tab in tabs {
            if tab.web.frame != rect { tab.web.frame = rect }
            tab.web.isHidden = tab !== active
        }
    }

    func pageCommand(_ request: Object) {
        guard let token = request["token"] as? Int, let id = request["id"] as? String else { return }
        let tab = id.isEmpty ? active : tabs.first { $0.id == id }
        let reply: (Any?,String?) -> Void = { [weak self] result, message in
            guard let self, !self.closing else { return }
            var job: Object = ["op":"reply","token":token]
            job["result"] = result
            job["error"] = message
            self.core.post(job)
        }
        guard let tab else { reply(nil,nil); return }
        tab.command(request,complete:reply)
    }

    @discardableResult
    func browser(_ command: String, _ arg: String = "") -> String? {
        guard !restoring, !closing, let tab = active else { return "当前窗口不可用。" }
        let web = tab.web
        let selected = arg.isEmpty ? tab : tabs.first { $0.id == arg }
        switch command {
        case "tabs:create":
            if !arg.isEmpty {
                guard let address = query("normalize",arg) else { return "无法打开此地址。" }
                open(address)
            } else {
                open()
                focusAddress()
            }
        case "tabs:close":
            if let selected { closeTab(selected) }
        case "tabs:activate":
            if let selected { active = selected }
            layout()
            changed(true)
        case "tabs:previous","tabs:next":
            let pos = tabs.firstIndex { $0 === tab } ?? 0
            active = tabs[(pos + (command == "tabs:next" ? 1 : tabs.count-1)) % tabs.count]
            layout()
            changed(true)
        case "tabs:navigate":
            guard let address = query("normalize",arg) else { return "请输入有效的网址或搜索词。" }
            tab.resetFailures()
            guard tab.load(address) else { return "网页地址无效或导航失败。" }
            window.makeFirstResponder(web)
        case "nav:address": focusAddress()
        case "nav:home": tab.home()
        case "nav:back": if web.canGoBack { web.goBack() }
        case "nav:forward": if web.canGoForward { web.goForward() }
        case "nav:reload":
            tab.resetFailures()
            if tab.loading && web.isLoading { web.stopLoading() } else { tab.reload() }
        case "nav:force":
            tab.resetFailures()
            if web.reloadFromOrigin() == nil { tab.reload() }
        case "nav:zoom-in","nav:zoom-out","nav:zoom-reset":
            let step: CGFloat = command == "nav:zoom-in" ? 1 : -1
            web.pageZoom = command == "nav:zoom-reset" ? 1 : min(30,max(5,(web.pageZoom*10).rounded()+step))/10
        case "collector:toggle","collector:close":
            sidebar = command == "collector:toggle" ? !sidebar : false
            layout()
            changed(true)
        case "files:menu": downloads.menu(web)
        case "file:pdf": downloads.exportPDF(web)
        case "file:folder": downloads.openFolder()
        case "file:attachment": downloads.request(web)
        case "orb:minimize": orb.show()
        case "page:collect":
            tab.snapshot { [weak self] response in
                if let message = response["error"] as? String { self?.notice("error",message) }
            }
        default: return "未知浏览器操作。"
        }
        return nil
    }

    private func focusAddress() {
        window.makeFirstResponder(toolbar.web)
        toolbar.web.evaluateJavaScript("document.querySelector('#url').select()")
    }
}
