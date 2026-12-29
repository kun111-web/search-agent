import AppKit
import UniformTypeIdentifiers
import WebKit

@MainActor
extension Desktop {
    func invoke(_ panel: Panel, _ cmd: String, _ args: [Any], _ prompt: String,
                _ done: @escaping (Object) -> Void) {
        guard valid(panel), !restoring, !closing else { done(["error":"正在恢复或退出"]); return }
        let cancelled: Object = ["result":["ok":false,"cancelled":true,"canceled":true]]
        let success: Object = ["result":["ok":true]]
        if !prompt.isEmpty && !confirm(prompt) { done(cancelled); return }
        let arg = args.first as? String ?? ""
        switch cmd {
        case "updates:install":
            guard downloads.idle else { done(["error":"请等待文件下载完成后再更新。"]); return }
            guard confirm("现在重启并安装已验证的新版？采集和筛选将停止，请先保存未提交的编辑。") else {
                done(cancelled)
                return
            }
            persist()
            restoring = true
            core.invoke(cmd) { [weak self] response in
                guard let self else { return }
                guard let data = response["result"] as? Object, let image = data["image"] as? String,
                      let version = data["version"] as? String else {
                    self.restoring = false
                    done(["error":response["error"] as? String ?? "更新未能就绪。"])
                    return
                }
                let app = Bundle.main.bundleURL
                DispatchQueue.global(qos:.userInitiated).async {
                    let update = try? AppUpdate.prepare(image:URL(fileURLWithPath:image), version:version, app:app)
                    DispatchQueue.main.async { [weak self] in
                        guard let self else { return }
                        self.restoring = false
                        guard let update, !self.closing, self.downloads.idle else {
                            done(["error":"更新未安装。请将应用移到可写的应用程序目录，等待下载完成后再试。"])
                            return
                        }
                        self.pendingUpdate = update
                        done(success)
                        NSApp.terminate(nil)
                    }
                }
            }
        case "browser:ready":
            done(["result":state])
            handshake(panel.role)
        case "sites:default": done(["result":defaults])
        case "page:collect":
            guard let active else { done(["error":"请先打开网页"]); return }
            active.snapshot(done)
        case "result:copy": done(copy(arg) ? success : ["error":"无法复制，剪贴板正忙或内容为空。"])
        case "orb:minimize": orb.show(); done(success)
        case "data:open", "data:backups":
            let url = support.appendingPathComponent(cmd == "data:open" ? "Search Agent" : "Search Agent Backups")
            DispatchQueue.global(qos:.utility).async { [weak self] in
                let opened: Bool
                do {
                    try FileManager.default.createDirectory(at:url,withIntermediateDirectories:true,
                                                            attributes:[.posixPermissions:0o700])
                    opened = url.resolvingSymlinksInPath().standardizedFileURL.path == url.standardizedFileURL.path
                } catch { opened = false }
                DispatchQueue.main.async { [weak self] in
                    guard let self, !self.closing, opened, !self.interactive || NSWorkspace.shared.open(url)
                    else { done(["error":"无法打开资料目录，请检查权限与符号链接。"]); return }
                    done(success)
                }
            }
        default:
            if panel === orbPanel {
                do { done(["result":try orb.request(cmd,args)]) }
                catch { done(["error":error.localizedDescription]) }
                return
            }
            if panel === toolbar || cmd == "collector:close" {
                if let error = browser(cmd,arg) { done(["error":error]) } else { done(success) }
                return
            }
            guard panel === collector else { done(["error":"界面没有操作权限"]); return }
            if cmd == "updates:check" && ProcessInfo.processInfo.environment["SEARCH_AGENT_NO_UPDATE_CHECK"] == "1" {
                done(["error":"已停用更新检查"])
                return
            }
            var path: URL?
            if cmd == "settings:import" || cmd == "archive:export" {
                path = chooseFile(importing: cmd == "settings:import", day:arg)
                if path == nil { done(cancelled); return }
            }
            if cmd == "data:restore" || cmd == "data:backup" { persist() }
            if cmd == "data:restore" { restoring = true }
            core.invoke(cmd,args:args,path:path) { [weak self] response in
                guard let self else { return }
                let success = response["error"] == nil
                if success && cmd == "updates:check", let info = response["result"] as? Object {
                    self.toolbar.event("updates:result",info)
                }
                if success && cmd == "settings:save",
                   let settings = response["result"] as? Object {
                    self.defaults = settings["defaultSites"] as? [Object] ?? []
                }
                if cmd == "data:ack" && success { self.announce = false }
                done(response)
                if cmd == "data:restore" {
                    self.restored = success
                    self.restoring = false
                    if success { NSApp.terminate(nil) }
                }
            }
        }
    }

    func confirm(_ text: String) -> Bool {
        #if MACOS_QA
        return scenario.confirm(text)
        #else
        let alert = NSAlert()
        alert.messageText = "Search Agent"
        alert.informativeText = text
        alert.addButton(withTitle:"取消")
        alert.addButton(withTitle:"确认")
        return alert.runModal() == .alertSecondButtonReturn
        #endif
    }

    func copy(_ text: String) -> Bool {
        guard !text.isEmpty, text.utf8.count <= 4 * 1024 * 1024 else { return false }
        #if MACOS_QA
        return scenario.copy(text)
        #else
        let board = NSPasteboard.general
        board.clearContents()
        return board.setString(text,forType:.string)
        #endif
    }

    private func chooseFile(importing: Bool, day: String) -> URL? {
        #if MACOS_QA
        return scenario.chooseFile(importing:importing)
        #else
        if importing {
            let panel = NSOpenPanel()
            panel.title = "导入可信 API 配置（仅读取，不执行脚本）"
            panel.canChooseDirectories = false
            panel.allowsMultipleSelection = false
            panel.resolvesAliases = false
            panel.allowedContentTypes = ["json","ps1"].compactMap { UTType(filenameExtension:$0) }
            return panel.runModal() == .OK ? panel.url : nil
        }
        let panel = NSSavePanel()
        panel.title = "导出归档（选择 .md、.csv 或 .json）"
        panel.nameFieldStringValue = "Search Agent 归档 \(day.isEmpty ? "全部" : day).md"
        panel.allowedContentTypes = ["md","csv","json"].compactMap { UTType(filenameExtension:$0) }
        panel.isExtensionHidden = false
        panel.canSelectHiddenExtension = false
        panel.canCreateDirectories = true
        return panel.runModal() == .OK ? panel.url : nil
        #endif
    }

    func installMenu() {
        let bar = NSMenu()
        func section(_ label: String) -> NSMenu {
            let menu = NSMenu(title:label)
            bar.addItem(withTitle:label,action:nil,keyEquivalent:"").submenu = menu
            return menu
        }
        func entry(_ menu: NSMenu, _ title: String, _ command: String, _ key: String = "",
                   _ mask: NSEvent.ModifierFlags = .command) {
            let item = menu.addItem(withTitle:title,action:#selector(menuCommand(_:)),keyEquivalent:key)
            item.keyEquivalentModifierMask = mask
            item.representedObject = command
            item.target = self
        }
        let app = section("Search Agent")
        entry(app,"关于 Search Agent","about")
        app.addItem(.separator())
        entry(app,"设置…","settings",",")
        app.addItem(.separator())
        app.addItem(withTitle:"隐藏 Search Agent",action:#selector(NSApplication.hide(_:)),keyEquivalent:"h")
        app.addItem(withTitle:"退出 Search Agent",action:#selector(NSApplication.terminate(_:)),keyEquivalent:"q")
        let file = section("文件")
        entry(file,"新建标签页","tabs:create","t")
        entry(file,"关闭标签页","tabs:close","w")
        file.addItem(.separator())
        entry(file,"下载当前 PDF","file:attachment")
        entry(file,"将网页存为 PDF…","file:pdf","p")
        entry(file,"打开下载文件夹","file:folder","j",[.command,.shift])
        let edit = section("编辑")
        for (title,selector,key) in [("撤销","undo:","z"),("重做","redo:","Z"),("剪切","cut:","x"),
                                     ("复制","copy:","c"),("粘贴","paste:","v"),("全选","selectAll:","a"),
                                     ("查找","performTextFinderAction:","f")] {
            let item = edit.addItem(withTitle:title,action:Selector(selector),keyEquivalent:key)
            if key == "f" { item.tag = NSTextFinder.Action.showFindInterface.rawValue }
        }
        let view = section("浏览")
        entry(view,"输入网址或搜索","nav:address","l")
        entry(view,"后退","nav:back","[")
        entry(view,"前进","nav:forward","]")
        entry(view,"主页","nav:home","h",[.command,.shift])
        entry(view,"刷新或停止","nav:reload","r")
        entry(view,"强制刷新","nav:force","r",[.command,.shift])
        entry(view,"放大","nav:zoom-in","=")
        entry(view,"缩小","nav:zoom-out","-")
        entry(view,"实际大小","nav:zoom-reset","0")
        entry(view,"上一个标签页","tabs:previous","[",[.command,.shift])
        entry(view,"下一个标签页","tabs:next","]",[.command,.shift])
        let collect = section("采集")
        entry(collect,"展开或收起采集助手","collector:toggle","a",[.command,.shift])
        entry(collect,"采集当前页","page:collect","c",[.command,.shift])
        entry(collect,"切换到悬浮球","orb:minimize","b",[.command,.shift])
        entry(collect,"停止采集","collect:stop")
        entry(collect,"停止筛选","filter:stop")
        let windows = section("窗口")
        windows.addItem(withTitle:"最小化",action:#selector(NSWindow.performMiniaturize(_:)),keyEquivalent:"m")
        windows.addItem(withTitle:"缩放",action:#selector(NSWindow.performZoom(_:)),keyEquivalent:"")
        entry(windows,"显示工作台","restore","1")
        NSApp.windowsMenu = windows
        NSApp.mainMenu = bar
    }

    @objc private func menuCommand(_ item: NSMenuItem) {
        guard let command = item.representedObject as? String, !closing, !restoring, orb != nil else { return }
        if command == "about" {
            let version = Bundle.main.object(forInfoDictionaryKey:"SearchAgentVersion") as? String ?? ""
            NSApp.orderFrontStandardAboutPanel(options:[.applicationVersion:version])
            return
        }
        if command == "restore" { reveal(); return }
        if command == "filter:stop" || command == "collect:stop" {
            core.invoke(command) { [weak self] result in
                if let error = result["error"] as? String { self?.notice("error",error) }
            }
            return
        }
        if !window.isVisible || window.isMiniaturized || orb.visible { reveal() }
        if command == "settings" {
            sidebar = true
            layout()
            changed(true)
            window.makeFirstResponder(collector.web)
            collector.web.evaluateJavaScript("document.querySelector('[data-tab=settings]').click()")
            return
        }
        if let message = browser(command) { notice("error",message) }
    }
}
