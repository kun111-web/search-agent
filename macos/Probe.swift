import WebKit

/// This handler records WebKit's frame handles in an isolated content world.
/// It never accepts page content, file paths, requests or executable code.
@MainActor
final class ProbeFrames: NSObject, WKScriptMessageHandler {
    static let world = WKContentWorld.world(name: "SearchAgent.ReadPage")
    weak var web: WKWebView?
    private var frames = [String: WKFrameInfo]()
    private let drain = query("drain")!
    private let first = query("probe")!
    let extract = query("extract")!
    private var installed = Set<String>()

    func install(_ controller: WKUserContentController) {
        let register = """
        (() => {
          if (self === top) return;
          const name = crypto.getRandomValues(new Uint32Array(4)).join("-");
          const post = alive => webkit.messageHandlers.readableFrame.postMessage([name, alive]);
          addEventListener("pagehide", () => post(false));
          addEventListener("pageshow", () => post(true));
          post(true);
        })();
        """
        controller.add(self, contentWorld: Self.world, name: "readableFrame")
        controller.addUserScript(WKUserScript(source: register, injectionTime: .atDocumentEnd,
                                               forMainFrameOnly: false, in: Self.world))
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard let web, message.webView === web, !message.frameInfo.isMainFrame,
              let body = message.body as? [Any], body.count == 2,
              let key = body[0] as? String, key.utf8.count < 64, let alive = body[1] as? Bool else { return }
        if !alive {
            frames[key] = nil
            installed.remove(key)
        } else if frames.count < 64 {
            frames[key] = message.frameInfo
        }
    }

    func reset() {
        frames.removeAll()
        installed.removeAll()
    }

    func dispose() {
        web?.configuration.userContentController.removeScriptMessageHandler(forName: "readableFrame", contentWorld: Self.world)
        web = nil
        reset()
    }

    func retire() {
        guard let web, let remove = query("remove") else { return }
        for target in [nil] + frames.values.map({ Optional($0) }) {
            web.evaluateJavaScript(remove, in: target, in: Self.world, completionHandler: nil)
        }
        installed.removeAll()
    }

    func read(snapshot: Bool, refresh: Bool, done: @escaping (Any?) -> Void) {
        guard let web else { done(nil); return }
        var parts = frames.count + 1 + (snapshot ? 1 : 0)
        var entries = [Object]()
        var body: Object?
        var label = ""
        var succeeded = false
        var completed = false
        func finish() {
            guard !completed else { return }
            parts -= 1
            if parts != 0 { return }
            completed = true
            if refresh { done(label); return }
            guard succeeded || body != nil else { done(nil); return }
            var result: Object = ["items":entries]
            result["snapshot"] = body
            done(result)
        }
        // A single stalled frame must not discard a successful main document.
        DispatchQueue.main.asyncAfter(deadline: .now() + 9) {
            if !completed { parts = 1; finish() }
        }
        if snapshot {
            web.evaluateJavaScript(extract, in: nil, in: Self.world) { result in
                guard !completed else { return }
                if case .success(let value) = result, var page = value as? Object {
                    page["excerpt"] = String((page["text"] as? String ?? "").prefix(20_000))
                    body = page
                }
                finish()
            }
        }
        let targets: [(String, WKFrameInfo?)] = [("",nil)] + frames.map { ($0.key, $0.value) }
        for (key, frame) in targets {
            let script = refresh ? query("refresh")! : (installed.contains(key) ? drain : first)
            web.evaluateJavaScript(script, in: frame, in: Self.world) { [weak self] result in
                guard !completed else { return }
                defer { finish() }
                guard let self, let current = self.web, current === web else { return }
                if let frame, self.frames[key] !== frame { return }
                switch result {
                case .success(let value):
                    if refresh {
                        if let text = value as? String, !text.isEmpty, text.count < 200 { label = text }
                    } else if let rows = value as? [Object] {
                        self.installed.insert(key)
                        entries.append(contentsOf: rows.prefix(max(0,2000 - entries.count)))
                        succeeded = true
                    } else { self.installed.remove(key) }
                case .failure(let error):
                    self.installed.remove(key)
                    if frame != nil, (error as? WKError)?.code == .javaScriptInvalidFrameTarget {
                        self.frames[key] = nil
                    }
                }
            }
        }
    }
}

@MainActor
extension Tab {
    func releaseWaiters(_ ok: Bool) {
        let pending = waiters
        waiters.removeAll()
        for next in pending.values { next(ok) }
    }

    private func whenReady(_ done: @escaping (Bool) -> Void) {
        if ready { done(true); return }
        guard waiters.count < 10, !paused, desktop != nil else { done(false); return }
        sequence += 1
        let index = sequence
        waiters[index] = done
        DispatchQueue.main.asyncAfter(deadline: .now() + 11) { [weak self] in
            self?.waiters.removeValue(forKey: index)?(false)
        }
    }

    func command(_ request: Object, complete: @escaping (Any?, String?) -> Void) {
        let action = request["action"] as? String ?? ""
        if action == "retire" {
            generation += 1
            monitoring = nil
            returning = false
            frames.retire()
            complete(true, nil)
            return
        }
        if paused && action != "navigate" { complete(["paused":true],nil); return }
        let run = generation
        if action == "navigate" {
            guard let text = request["url"] as? String, let address = query("normalize",text), load(address)
            else { complete(nil, "无法导航到此页面"); return }
        }
        if action == "reload" {
            guard atSource else { complete(nil,"等待返回原来源"); return }
            reload()
        }
        whenReady { [weak self] loaded in
            guard let self, self.desktop != nil else { complete(nil,nil); return }
            guard loaded, run == self.generation else { complete(nil,"网页加载超时或采集已结束"); return }
            switch action {
            case "resolve", "navigate", "reload":
                complete(["id":self.id,"url":self.url,"title":self.title],nil)
            case "poll":
                guard let url = request["url"] as? String, webpage(url) else {
                    complete(nil, "采集地址无效")
                    return
                }
                if self.monitoring != url { self.monitoring = url; self.returning = false }
                if !self.atSource {
                    guard !self.returning else { complete(["diverted":true],nil); return }
                    self.returning = true
                    guard self.load(url) else { complete(nil,"无法返回采集页面"); return }
                    self.whenReady { [weak self] ok in
                        guard let self, self.desktop != nil else { complete(nil,nil); return }
                        guard ok, self.generation == run, self.atSource else { complete(["diverted":true],nil); return }
                        self.returning = false
                        self.read(snapshot: true, refresh: false, complete)
                    }
                    return
                }
                self.returning = false
                self.read(snapshot: request["snapshot"] as? Bool == true, refresh: false, complete)
            case "refresh", "scroll":
                guard self.atSource else { complete(nil,"等待返回原来源"); return }
                if action == "refresh" { self.read(snapshot: false, refresh: true, complete) }
                else {
                    self.web.evaluateJavaScript("window.scrollTo(0,0)", in: nil, in: ProbeFrames.world) { _ in complete(true, nil) }
                }
            default:
                complete(nil,"未知网页操作")
            }
        }
    }

    private var atSource: Bool {
        guard let monitoring else { return true }
        return query("same",url,monitoring) != nil && query("same",web.url?.absoluteString ?? "",monitoring) != nil
    }

    private func read(snapshot: Bool, refresh: Bool, _ done: @escaping (Any?,String?) -> Void) {
        let run = generation, page = epoch
        frames.read(snapshot: snapshot, refresh: refresh) { [weak self] response in
            guard let self, self.desktop != nil else { done(nil,nil); return }
            guard run == self.generation, page == self.epoch, self.ready, self.atSource else {
                done(nil,"网页已重新导航")
                return
            }
            done(response,response == nil ? "页面脚本暂不可用" : nil)
        }
    }

    func snapshot(_ done: @escaping (Object) -> Void) {
        guard !capturePending else { done(["error":"正在提取，请稍候。"]); return }
        capturePending = true
        let initial = epoch
        whenReady { [weak self] ok in
            guard let self, ok, self.epoch == initial, webpage(self.url) else {
                self?.capturePending = false
                done(["error":"请等待普通网页加载完成后再采集。"])
                return
            }
            var finished = false
            @MainActor func finish(_ response: Object) {
                if finished { return }
                finished = true
                self.capturePending = false
                done(response)
            }
            DispatchQueue.main.asyncAfter(deadline: .now() + 11) { finish(["error":"网页响应超时。"]) }
            self.web.evaluateJavaScript(self.frames.extract, in: nil, in: ProbeFrames.world) { result in
                guard !finished, let desktop = self.desktop, self.epoch == initial, self.ready,
                      case .success(let value) = result, var page = value as? Object,
                      let text = page["text"] as? String else {
                    finish(["error":"网页已跳转或无法读取正文，请重试。"])
                    return
                }
                page["tabId"] = self.id
                page["url"] = self.url
                page["title"] = self.title
                page["collectedAt"] = Int64(Date().timeIntervalSince1970 * 1000)
                page["textLength"] = text.utf16.count
                page["excerpt"] = String(text.prefix(6000))
                desktop.sidebar = true
                desktop.layout()
                desktop.changed(true)
                desktop.collector.event("page:collected",page)
                finish(["result":["ok":true]])
            }
        }
    }
}
