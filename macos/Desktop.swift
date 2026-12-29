import AppKit
import WebKit

@main @MainActor
final class Desktop: NSObject, NSApplicationDelegate, NSWindowDelegate {
    static weak var current: Desktop?

    static func main() {
        let app = NSApplication.shared
        #if MACOS_QA
        if ProcessInfo.processInfo.environment["SEARCH_AGENT_QA_CLEANUP"] == "1" {
            app.setActivationPolicy(.accessory)
            let cleanup = Scenario()
            DispatchQueue.main.async { cleanup.removeStore() }
            withExtendedLifetime(cleanup) { app.run() }
            return
        }
        #endif
        let desktop = Desktop()
        current = desktop
        app.delegate = desktop
        app.setActivationPolicy(desktop.interactive ? .regular : .accessory)
        withExtendedLifetime(desktop) { app.run() }
    }

    #if MACOS_QA
    let scenario = Scenario()
    let interactive = false
    lazy var support = scenario.root
    lazy var webData = WKWebsiteDataStore(forIdentifier: scenario.dataID)
    lazy var downloads = Downloads(directory: support.appendingPathComponent("Downloads"), interactive: false)
    #else
    let interactive = true
    let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
    let webData = WKWebsiteDataStore.default()
    let downloads = Downloads()
    #endif

    let core = Core()
    let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1280, height: 820),
                          styleMask: [.titled, .closable, .miniaturizable, .resizable],
                          backing: .buffered, defer: false)
    var toolbar: Panel!
    var collector: Panel!
    var orbPanel: Panel?
    var orb: Orb!
    var tabs = [Tab]()
    var nextID = 0
    var active: Tab?
    var sidebar = false
    var defaults = [Object]()
    var migration = Object()
    var announce = false
    var closing = false
    var restoring = false
    var restored = false
    var pendingUpdate: AppUpdate?
    private var started = false
    private var presented = false
    private var failures = [String:Int]()
    private var handshakes = Set<String>()
    private var loaded = Set<String>()
    private var activity: NSObjectProtocol?
    private var panelEvents = [Object]()
    private var panelFlush: DispatchWorkItem?
    private var broadcast: DispatchWorkItem?
    private var save: DispatchWorkItem?
    private var fatalMessage: String?

    func applicationDidFinishLaunching(_ notification: Notification) {
        window.delegate = self
        window.title = "Search Agent"
        window.isReleasedWhenClosed = false
        window.contentMinSize = NSSize(width: 860, height: 540)
        if let screen = NSScreen.main {
            let area = screen.visibleFrame
            let size = NSSize(width: min(1340,area.width * 0.94), height: min(900,area.height * 0.93))
            window.setFrame(NSRect(x:area.midX - size.width/2, y:area.midY - size.height/2,
                                   width:size.width,height:size.height), display:false)
        }
        if interactive { window.setFrameAutosaveName("SearchAgentMain") }
        installMenu()
        downloads.notice = { [weak self] kind, message in self?.notice(kind,message) }
        downloads.settled = { [weak self] web in
            guard let self, let tab = self.tabs.first(where: { $0.web === web }), tab.closeWhenIdle else { return }
            self.closeTab(tab)
        }
        if !core.start(support) { failure("无法启动后台服务，请重试。") }
    }

    private func start(_ data: Object) {
        guard !started else { return }
        defaults = data["sites"] as? [Object] ?? []
        migration = data["migration"] as? Object ?? [:]
        announce = data["announce"] as? Bool == true
        let session = data["session"] as? Object ?? [:]
        sidebar = (session["collectorOpen"] as? Bool == true) || announce
        orb = Orb(preferences: data["panel"] as? Object ?? [:],
            create: { [unowned self] in
                let panel = Panel(role:"orb", desktop:self)
                self.orbPanel = panel
                return panel.web
            },
            send: { [weak self] web, channel, payload in
                guard let self, self.orbPanel?.web === web else { return }
                self.orbPanel?.event(channel,payload)
            },
            visibility: { [weak self] shown in
                if shown { self?.window.orderOut(nil) } else { self?.reveal() }
            },
            changed: { [weak self] in self?.changed(true) },
            copy: { [weak self] in self?.copy($0) ?? false },
            dispose: { [weak self] web in
                guard let self, self.orbPanel?.web === web else { return }
                self.orbPanel?.dispose()
                self.orbPanel = nil
            })
        toolbar = Panel(role:"chrome", desktop:self)
        collector = Panel(role:"collector", desktop:self)
        window.contentView?.addSubview(toolbar.web)
        window.contentView?.addSubview(collector.web)
        var entries = session["tabs"] as? [Object] ?? []
        if entries.isEmpty { entries = defaults }
        let index = session["activeIndex"] as? Int ?? 0
        for (i, entry) in entries.prefix(30).enumerated() {
            guard let url = entry["url"] as? String, webpage(url) else { continue }
            open(url, title:entry["title"] as? String ?? entry["label"] as? String, activate:i == index || tabs.isEmpty)
        }
        if tabs.isEmpty { open() }
        started = true
        layout()
        changed(false)
        DispatchQueue.main.asyncAfter(deadline: .now() + 45) { [weak self] in
            guard let self, !self.presented, !self.closing else { return }
            self.failure("工作台未能完成加载，请退出后重试。")
        }
    }

    func receive(_ event: Object) {
        guard let kind = event["type"] as? String else { return }
        if kind == "failure" {
            failure(event["message"] as? String ?? "本地数据服务已停止。")
            return
        }
        guard !closing else { return }
        switch kind {
        case "ready": start(event)
        case "event":
            if let data = event["data"] as? Object { agentEvent(data) }
        case "browser": pageCommand(event)
        case "warning": notice("error",event["message"] as? String ?? "偏好未能保存。")
        case "result":
            flush()
            core.complete(event)
        case "preview":
            guard let token = event["token"] as? Int, let prompt = event["message"] as? String else { return }
            let approved = !restoring && confirm(prompt)
            core.post(["op":"import","token":token,"confirmed":approved])
        default: break
        }
    }

    func panelLoaded(_ panel: Panel) {
        if panel === orbPanel {
            orb.ready(panel.web)
        } else if panel === collector || panel === toolbar {
            loaded.insert(panel.role)
            present()
        }
    }

    func handshake(_ role: String) {
        handshakes.insert(role)
        present()
    }

    private func present() {
        guard loaded.count == 2, handshakes.count == 2, started, !closing else { return }
        if announce { collector.event("data:migration",migration) }
        changed(false)
        guard !presented else { return }
        presented = true
        // Reopening the window or rebuilding a panel must not trigger a check.
        if ProcessInfo.processInfo.environment["SEARCH_AGENT_NO_UPDATE_CHECK"] != "1" {
            collector.event("updates:startup",true)
        }
        if interactive {
            window.makeKeyAndOrderFront(nil)
        } else {
            window.orderBack(nil)
        }
        #if MACOS_QA
        scenario.begin(self)
        #endif
    }

    func panelFailed(_ panel: Panel) {
        guard !closing else { return }
        if panel === orbPanel {
            orb.failed(panel.web)
            notice("error","悬浮球未能加载，已返回工作台。")
            return
        }
        guard panel === toolbar || panel === collector else { return }
        let role = panel.role
        failures[role,default:0] += 1
        guard failures[role,default:0] <= 2 else { failure("工作台反复加载失败，请重启应用。"); return }
        handshakes.remove(role)
        loaded.remove(role)
        panel.dispose()
        let next = Panel(role:role,desktop:self)
        if panel === toolbar { toolbar = next } else { collector = next }
        window.contentView?.addSubview(next.web)
        layout()
    }

    func valid(_ panel: Panel) -> Bool {
        panel === toolbar || panel === collector || (panel === orbPanel && panel.web === orb.view)
    }

    func notice(_ kind: String, _ message: String) {
        toolbar?.event("files:event",["state":kind,"message":message])
        #if MACOS_QA
        scenario.notice(kind,message)
        #endif
    }

    private func agentEvent(_ data: Object) {
        let running = orb.running
        orb.receive(data)
        if orb.running != running {
            if orb.running && activity == nil {
                activity = ProcessInfo.processInfo.beginActivity(options: [.userInitiatedAllowingIdleSystemSleep],
                    reason: "监控选中的网页并归档新内容")
            } else if !orb.running { endActivity() }
            changed(false)
        }
        panelEvents.append(data)
        if panelEvents.count >= 32 { flush(); return }
        if panelFlush == nil {
            let work = DispatchWorkItem { [weak self] in self?.flush() }
            panelFlush = work
            DispatchQueue.main.asyncAfter(deadline:.now() + .milliseconds(55),execute:work)
        }
    }

    private func endActivity() {
        if let activity { ProcessInfo.processInfo.endActivity(activity) }
        activity = nil
    }

    private func flush() {
        panelFlush?.cancel()
        panelFlush = nil
        if !panelEvents.isEmpty {
            collector?.event("agent:events",panelEvents)
            panelEvents.removeAll(keepingCapacity:true)
        }
    }

    func changed(_ persist: Bool) {
        guard started, !closing, !restoring else { return }
        if broadcast == nil {
            let work = DispatchWorkItem { [weak self] in
                guard let self, !self.closing else { return }
                self.broadcast = nil
                let state = self.state
                self.toolbar.event("browser:state",state)
                self.collector.event("browser:state",state)
            }
            broadcast = work
            DispatchQueue.main.asyncAfter(deadline:.now() + .milliseconds(45),execute:work)
        }
        if persist && save == nil {
            let work = DispatchWorkItem { [weak self] in self?.persist() }
            save = work
            DispatchQueue.main.asyncAfter(deadline:.now() + .milliseconds(350),execute:work)
        }
    }

    func persist() {
        save?.cancel()
        save = nil
        guard started, !restoring, !restored else { return }
        core.post(["op":"persist","session":session,"panel":orb.preferences])
    }

    func failure(_ text: String) {
        guard fatalMessage == nil else { return }
        fatalMessage = text
        if interactive {
            let alert = NSAlert()
            alert.messageText = "Search Agent 遇到问题"
            alert.informativeText = text
            alert.runModal()
        }
        #if MACOS_QA
        scenario.fail("startup")
        #else
        if !closing { NSApp.terminate(nil) }
        #endif
    }

    func reveal() {
        guard started, !closing else { return }
        if orb.view != nil { orb.restore(); return }
        if window.isMiniaturized { window.deminiaturize(nil) }
        if interactive { NSApp.activate(ignoringOtherApps:true) }
        window.makeKeyAndOrderFront(nil)
        layout()
        changed(false)
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        reveal()
        return false
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        guard !closing else { return true }
        if orb.running || !downloads.idle { orb.show() }
        else { sender.orderOut(nil) }
        persist()
        return false
    }

    func windowDidResize(_ notification: Notification) { layout() }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        if closing { return .terminateLater }
        if restoring && !restored && fatalMessage == nil {
            notice("error","恢复正在进行，请稍候。")
            return .terminateCancel
        }
        if !downloads.idle && !restored && fatalMessage == nil && !confirm("下载尚未结束。确认取消未完成的下载并退出？") {
            return .terminateCancel
        }
        closing = true
        #if MACOS_QA
        scenario.terminating()
        #endif
        broadcast?.cancel()
        panelFlush?.cancel()
        persist()
        endActivity()
        downloads.shutdown()
        for tab in tabs { tab.close() }
        orb?.close()
        toolbar?.dispose()
        collector?.dispose()
        window.orderOut(nil)
        core.stop { [weak self] saved in
            guard let self else { return }
            #if MACOS_QA
            self.scenario.ended()
            #else
            if let update = self.pendingUpdate {
                if saved && update.swap() {
                    let config = NSWorkspace.OpenConfiguration()
                    config.createsNewApplicationInstance = true
                    NSWorkspace.shared.openApplication(at:update.app,configuration:config) { app, error in
                        let launched = app != nil && error == nil
                        RunLoop.main.perform(inModes:[.default,.modalPanel]) {
                            MainActor.assumeIsolated {
                                if launched {
                                    update.launched()
                                } else {
                                    let message = update.swap() ? "新版无法启动，已恢复旧程序。请重新打开应用。" : "新版无法启动，请从备份恢复。"
                                    let alert = NSAlert()
                                    alert.messageText = message
                                    alert.runModal()
                                }
                                sender.reply(toApplicationShouldTerminate:true)
                            }
                        }
                        CFRunLoopWakeUp(CFRunLoopGetMain())
                    }
                    return
                }
                let alert = NSAlert()
                alert.messageText = "更新未安装，旧程序已保留。请检查可用空间及应用目录权限。"
                alert.runModal()
            } else if self.restored {
                let config = NSWorkspace.OpenConfiguration()
                config.createsNewApplicationInstance = true
                NSWorkspace.shared.openApplication(at:Bundle.main.bundleURL,configuration:config) { _, _ in }
            }
            #endif
            sender.reply(toApplicationShouldTerminate: true)
        }
        return .terminateLater
    }
}
