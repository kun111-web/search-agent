// Built only into the separate MACOS_QA target. The harness communicates over
// inherited pipes. A web page has no access to these operations.
#if MACOS_QA
import AppKit
import Darwin
import WebKit

@MainActor
final class Scenario {
    let root: URL
    let dataID: UUID
    private weak var desktop: Desktop?
    private var confirmNext = false
    private var prompts = 0
    private var selection: String?
    private var notices = [String]()
    private let board = NSPasteboard.withUniqueName()
    private var cleanupView: WKWebView?

    init() {
        let args = CommandLine.arguments
        // URL.standardizedFileURL may shorten /private/var to /var. Compare
        // actual filesystem locations and pass a symlink-free root to Rust.
        func absolute(_ name: String) -> String {
            guard let resolved = realpath(name, nil) else { exit(50) }
            defer { free(resolved) }
            return String(cString: resolved)
        }
        guard args.count == 3, let uuid = UUID(uuidString: args[2]),
              Bundle.main.bundleIdentifier == "com.searchagent.desktop.qa" else { exit(51) }
        let base = absolute(NSTemporaryDirectory())
        let path = absolute(args[1])
        guard (path as NSString).deletingLastPathComponent == base else { exit(52) }
        guard (path as NSString).lastPathComponent.hasPrefix("native-test-") else { exit(58) }
        guard let keys = ProcessInfo.processInfo.environment["SEARCH_AGENT_QA_KEYCHAIN_DIR"],
              absolute(keys) == path + "/keys" else { exit(59) }
        guard (try? String(contentsOfFile:path + "/id", encoding:.utf8)) == uuid.uuidString else { exit(60) }
        root = URL(fileURLWithPath:path, isDirectory:true)
        dataID = uuid
    }

    // WebKit partitions named profiles by application. Run the cleanup pass
    // under this same QA bundle ID after the last process has released the store.
    func removeStore() {
        board.releaseGlobally()
        DispatchQueue.main.asyncAfter(deadline:.now() + 25) { exit(55) }
        // Initialize WebKit before enumerating profiles. Never open the
        // persistent store being removed here.
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        cleanupView = WKWebView(frame:.zero, configuration:config)
        cleanupView?.evaluateJavaScript("1") { [self] value, error in
            guard error == nil, value as? Int == 1 else { exit(61) }
            removeProfile()
        }
    }

    private func removeProfile() {
        let id = dataID
        WKWebsiteDataStore.fetchAllDataStoreIdentifiers { ids in
            guard ids.contains(id) else { NSApp.terminate(nil); return }
            WKWebsiteDataStore.remove(forIdentifier:id) { error in
                guard error == nil else { exit(56) }
                WKWebsiteDataStore.fetchAllDataStoreIdentifiers { remaining in
                    guard !remaining.contains(id) else { exit(57) }
                    NSApp.terminate(nil)
                }
            }
        }
    }

    func begin(_ desktop: Desktop) {
        self.desktop = desktop
        reply(["ready":true, "cpu":NSRunningApplication.current.executableArchitecture])
        DispatchQueue.global(qos:.utility).async { [weak self] in
            while let line = readLine() {
                DispatchQueue.main.async { [weak self] in self?.execute(line) }
            }
            DispatchQueue.main.async { NSApp.terminate(nil) }
        }
    }

    func fail(_ message: String) -> Never {
        reply(["fatal":true, "toolbar":Desktop.current?.toolbar?.diagnostics ?? [:],
               "collector":Desktop.current?.collector?.diagnostics ?? [:]])
        exit(53)
    }

    func notice(_ kind: String, _ message: String) {
        notices.append(kind)
    }

    func confirm(_ prompt: String) -> Bool {
        prompts += 1
        defer { confirmNext = false }
        return confirmNext && !prompt.isEmpty
    }

    func chooseFile(importing: Bool) -> URL? {
        guard let name = selection else { return nil }
        selection = nil
        if importing ? !["import.json","import.ps1"].contains(name)
                     : !["results.md","results.csv","results.json"].contains(name) { return nil }
        return root.appendingPathComponent(name)
    }

    func copy(_ text: String) -> Bool {
        board.clearContents()
        return board.setString(text,forType:.string)
    }

    func terminating() {
        reply(["terminating":true])
    }

    func ended() {
        board.releaseGlobally()
        reply(["ended":true])
    }

    private func reply(_ data: Object) {
        guard var encoded = try? JSONSerialization.data(withJSONObject: data) else { exit(54) }
        encoded.append(10)
        FileHandle.standardOutput.write(encoded)
    }

    private func execute(_ line: String) {
        guard let app = desktop,
              let args = try? JSONSerialization.jsonObject(with: Data(line.utf8)) as? Object,
              let op = args["op"] as? String else { fail("input") }
        let name = args["name"] as? String ?? ""
        switch op {
        case "state":
            var state = app.state
            state["webLoading"] = app.active?.web.isLoading
            state["documentReady"] = app.active?.ready
            state["epoch"] = app.active?.epoch
            state["width"] = app.active?.web.frame.width
            state["zoom"] = app.active?.web.pageZoom
            state["shown"] = app.window.isVisible
            state["mini"] = app.window.isMiniaturized
            state["orb"] = app.orb.visible
            state["above"] = app.orb.view?.window?.level == .floating
            state["prefs"] = app.orb.preferences
            state["clipboard"] = board.string(forType:.string) ?? ""
            state["prompts"] = prompts
            state["notices"] = notices
            reply(["value":state])
            return
        case "js":
            let web: WKWebView?
            switch name {
            case "toolbar": web = app.toolbar.web
            case "collector": web = app.collector.web
            case "orb": web = app.orb.view
            default: web = app.tabs.first(where: { $0.id == name })?.web
            }
            guard let web, let source = args["source"] as? String else { reply(["error":"view"]); return }
            web.callAsyncJavaScript("return JSON.stringify((await (\(source))) ?? null)",
                                    arguments:[:], in:nil, in:.page) { [weak self] result in
                switch result {
                case .success(let value):
                    if let json = value as? String { self?.reply(["json":json]) }
                    else { self?.reply(["error":"result"]) }
                case .failure(let error):
                    let e = error as NSError
                    self?.reply(["error":e.domain + " " + String(e.code),
                                 "line":e.userInfo["WKJavaScriptExceptionLineNumber"] as? Int ?? 0])
                }
            }
            return
        case "menu":
            for item in NSApp.mainMenu?.items ?? [] {
                guard let menu = item.submenu else { continue }
                if let i = menu.items.firstIndex(where: { $0.representedObject as? String == name }) {
                    menu.performActionForItem(at:i)
                    reply(["value":true])
                    return
                }
            }
            reply(["error":"menu"])
            return
        case "file": selection = name
        case "accept": confirmNext = true
        case "red": app.window.performClose(nil)
        case "mini": app.window.miniaturize(nil)
        case "reopen": _ = app.applicationShouldHandleReopen(NSApp, hasVisibleWindows: false)
        case "quit": NSApp.terminate(nil); return
        default: fail("operation")
        }
        reply(["value":true])
    }
}
#endif
