import AppKit
import WebKit

// Each panel is a single immutable document with its own data store and
// controller. No delegate from this class is used for browsing or popups.
@MainActor
final class Panel: NSObject, WKScriptMessageHandler, WKNavigationDelegate {
    let role: String
    let web: WKWebView
    private weak var desktop: Desktop?
    private var initial: WKNavigation?
    private var committed = false
    private var allowedLoad = false
    private var failed = false
    private let origin: URL
    #if MACOS_QA
    private(set) var diagnostics = [String:Bool]()
    #endif

    init(role: String, desktop: Desktop) {
        self.role = role
        self.desktop = desktop
        origin = URL(string: "https://\(role).search-agent.invalid/")!
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.preferences.javaScriptCanOpenWindowsAutomatically = false
        if #available(macOS 14.0, *) { config.preferences.inactiveSchedulingPolicy = .none }
        web = WKWebView(frame: .zero, configuration: config)
        super.init()
        web.navigationDelegate = self
        config.userContentController.add(self, name: "workbench")
        initial = web.loadHTMLString(query("html",role)!, baseURL: origin)
    }

    func dispose() {
        desktop = nil
        committed = false
        web.configuration.userContentController.removeScriptMessageHandler(forName: "workbench")
        web.navigationDelegate = nil
        web.stopLoading()
        web.removeFromSuperview()
    }

    func webView(_ view: WKWebView, decidePolicyFor action: WKNavigationAction,
                 decisionHandler: @escaping @MainActor @Sendable (WKNavigationActionPolicy) -> Void) {
        #if MACOS_QA
        diagnostics["actionURL"] = action.request.url == origin
        diagnostics["actionMain"] = action.targetFrame?.isMainFrame == true
        #endif
        guard view === web, !allowedLoad, action.targetFrame?.isMainFrame == true,
              action.request.url == origin else { decisionHandler(.cancel); return }
        allowedLoad = true
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
        guard webView === web, navigation === initial, web.url == origin, !committed else {
            fail()
            return
        }
        committed = true
        #if MACOS_QA
        diagnostics["commit"] = true
        #endif
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard committed && navigation === initial else { fail(); return }
        #if MACOS_QA
        diagnostics["finished"] = true
        #endif
        desktop?.panelLoaded(self)
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) { fail() }
    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) { fail() }
    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) { fail() }

    private func fail() {
        guard !failed else { return }
        failed = true
        committed = false
        DispatchQueue.main.async { [weak self] in
            if let self { self.desktop?.panelFailed(self) }
        }
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        #if MACOS_QA
        diagnostics["messageOrigin"] = message.frameInfo.securityOrigin.host == origin.host
        diagnostics["messageURL"] = message.frameInfo.request.url == origin
        diagnostics["messageMain"] = message.frameInfo.isMainFrame
        #endif
        guard let desktop, committed, message.name == "workbench", message.webView === web,
              controller === web.configuration.userContentController,
              message.frameInfo.isMainFrame, message.frameInfo.request.url == origin, web.url == origin,
              message.frameInfo.securityOrigin.protocol == "https",
              message.frameInfo.securityOrigin.host == origin.host,
              let raw = message.body as? String, raw.utf8.count <= 4 * 1024 * 1024,
              let prompt = query("authorize", role, raw),
              let request = try? JSONSerialization.jsonObject(with: Data(raw.utf8)) as? Object,
              let id = request["id"] as? Int, let command = request["channel"] as? String,
              let args = request["args"] as? [Any] else { return }
        #if MACOS_QA
        if command == "browser:ready" { diagnostics["ready"] = true }
        #endif
        desktop.invoke(self, command, args, prompt) { [weak self] response in
            var body: Object = ["id":id]
            if let error = response["error"] as? String { body["error"] = error }
            else { body["result"] = response["result"] ?? NSNull() }
            self?.send(body)
        }
    }

    func event(_ channel: String, _ payload: Any) {
        send(["channel":channel, "payload":payload])
    }

    private func send(_ message: Object) {
        guard committed, web.url == origin, desktop != nil else { return }
        // Structured arguments keep page text and model output out of code.
        web.callAsyncJavaScript("window.__receiveNative(message)", arguments: ["message":message],
                                in: nil, in: .page, completionHandler: nil)
    }
}
