// A small diagnostic for CI images. An SDK alone cannot validate WebKit's
// rendering process, the GUI session, or work in a background window.
import AppKit
import WebKit

@main @MainActor
final class Host: NSObject, WKNavigationDelegate {
    let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 640, height: 480),
                          styleMask: [.titled], backing: .buffered, defer: false)
    let web: WKWebView
    let world = WKContentWorld.world(name: "HostProbe")

    override init() {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        if #available(macOS 14.0, *) {
            configuration.preferences.inactiveSchedulingPolicy = .none
        }
        web = WKWebView(frame: .zero, configuration: configuration)
        super.init()
    }

    static func main() {
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        let test = Host()
        test.window.contentView = test.web
        test.web.navigationDelegate = test
        test.window.orderBack(nil)
        test.web.loadHTMLString("<p id='ticks'>0</p><script>setInterval(()=>ticks.textContent=+ticks.textContent+1, 250)</script>", baseURL: nil)
        DispatchQueue.main.asyncAfter(deadline: .now() + 40) {
            print("No WebKit reply before timeout")
            exit(1)
        }
        withExtendedLifetime(test) { app.run() }
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        web.evaluateJavaScript("window.probe = true", in: nil, in: world) { result in
            guard case .success = result else { exit(2) }
            self.window.orderOut(nil)
            DispatchQueue.main.asyncAfter(deadline: .now() + 4) {
                self.web.evaluateJavaScript("typeof probe === 'undefined' && +document.querySelector('#ticks').textContent") { value, _ in
                    let ticks = value as? Int ?? 0
                    print("Hidden WKWebView timer events in four seconds: \(ticks)")
                    exit(ticks > 0 ? 0 : 3)
                }
            }
        }
    }
}
