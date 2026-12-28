import AppKit
import WebKit

@main
@MainActor
enum OrbTests {
    typealias Record = [String: Any]

    static func main() throws {
        geometry()
        inbox()
        _ = NSApplication.shared
        precondition(!NSScreen.screens.isEmpty, "A macOS GUI session is required")
        try lifecycle()
        print("Orb: geometry, hit regions, movement, unread state, panel and isolated copy passed")
    }

    private static func geometry() {
        let left = CGRect(x: -1600, y: -340, width: 1600, height: 980)
        let main = CGRect(x: 0, y: 40, width: 1440, height: 840)
        let above = CGRect(x: -240, y: 900, width: 1280, height: 760)
        let screens = [left, main, above]
        let size = CGSize(width: 300, height: 260)
        precondition(OrbGeometry.nearest(CGPoint(x: -300, y: 5), in: screens) == left)
        precondition(OrbGeometry.nearest(CGPoint(x: 50, y: 1400), in: screens) == above)
        precondition(OrbGeometry.nearest(CGPoint(x: -1500, y: 5), in: [main]) == main)
        precondition(OrbGeometry.nearest(.zero, in: []) == nil)
        for area in screens {
            for x in [area.minX - 100, area.midX, area.maxX + 100] {
                for y in [area.minY - 80, area.midY, area.maxY + 100] {
                    for expanded in [false, true] {
                        let g = OrbGeometry(area: area, anchor: CGPoint(x: x, y: y),
                                            size: size, expanded: expanded)
                        precondition(area.contains(g.frame) && g.frame.contains(g.ball))
                        precondition(g.frame.maxY - g.ball.maxY >= 46)
                        precondition(g.layout["ballTop"] as? CGFloat == g.frame.maxY - g.ball.maxY)
                        precondition(g.hit(CGPoint(x: g.ball.midX, y: g.ball.midY)))
                        precondition(!g.hit(g.ball.origin))
                        precondition(!g.hit(CGPoint(x: g.frame.midX, y: g.frame.maxY - 5)))
                        if expanded {
                            guard let p = g.panel else { fatalError("Missing expanded panel") }
                            precondition(p.size == size && g.frame.contains(p))
                            precondition(g.hit(CGPoint(x: p.midX, y: p.midY)))
                            precondition(g.left ? p.maxX + 10 == g.ball.minX : p.minX == g.ball.maxX + 10)
                        } else {
                            precondition(g.panel == nil && g.frame.size == CGSize(width: 232, height: 110))
                        }
                    }
                }
            }
        }
        let farAway = CGPoint(x: -2000, y: 4000)
        let huge = OrbGeometry(area: main, anchor: farAway, size: CGSize(width: 4000, height: 4000),
                               expanded: true)
        precondition(main.contains(huge.frame) && !huge.left)
        var anchor: CGPoint?
        var current = size
        let drag = OrbMotion.move(offset: CGPoint(x: 33, y: 29))
        drag.advance(CGPoint(x: -1560, y: -100), anchor: &anchor, size: &current)
        let edge = OrbGeometry(area: left, anchor: anchor, size: size, expanded: true, snap: true)
        precondition(edge.ball.minX == left.minX && edge.ball.minY == -129)
        let resize = OrbMotion.resize(start: .zero, size: size, left: true)
        resize.advance(CGPoint(x: -35, y: -20), anchor: &anchor, size: &current)
        precondition(current == CGSize(width: 335, height: 300))
        resize.advance(CGPoint(x: 500, y: 500), anchor: &anchor, size: &current)
        precondition(current == CGSize(width: 220, height: 150))
        let right = OrbMotion.resize(start: .zero, size: size, left: false)
        right.advance(CGPoint(x: 5000, y: -5000), anchor: &anchor, size: &current)
        precondition(current == CGSize(width: 4000, height: 4000))
    }

    private static func inbox() {
        var state = OrbInbox()
        let rows: [Record] = (0..<150).map { i in
            ["ts": i / 2, "arrival": i, "raw": "\(i)", "originId": "\(i % 2)"]
        }
        _ = state.receive(["type": "articles", "fresh": rows + rows])
        _ = state.receive(["type": "articles", "fresh": rows])
        _ = state.receive(["type": "articles", "articles": []])
        precondition(state.cards.count == 120)
        precondition(state.cards.first?["arrival"] as? Int == 149)
        precondition(state.cards.last?["arrival"] as? Int == 30)
        _ = state.receive(["type": "sources", "sources": [["id": "0"], ["id": "1"]]])
        precondition(state.sources.count == 2 && state.cards.count == 120)
        _ = state.receive(["type": "status", "message": "采集中", "running": true])
        precondition(state.running && state.status["collect"] as? String == "采集中")
        _ = state.receive(["type": "filtering", "active": true, "retry": 2])
        _ = state.receive(["type": "filtering", "active": false])
        precondition(state.status["model"] as? String == "正在重连（第 2 次）")
        _ = state.receive(["type": "filtering", "active": true, "pending": 3, "count": 5])
        precondition(state.status["model"] as? String == "正在筛 5 条，还排着 3 条")
        _ = state.receive(["type": "filtering", "passthrough": true])
        precondition(state.status["modelWarn"] as? Bool == true)
        _ = state.receive(["type": "agent-status", "running": false, "message": "已停止"])
        _ = state.receive(["type": "status", "running": false])
        precondition(!state.running)
        state.clear()
        _ = state.receive(["type": "articles", "fresh": [["title": "同题"], ["title": "同题"]]])
        precondition(state.cards.count == 1 && state.sources.count == 2)
    }

    private static func lifecycle() throws {
        var copies: [String] = [], visibility: [Bool] = []
        var payloads: [String: Record] = [:]
        var edits = 0, disposed = 0
        func makeOrb(_ data: Record) -> Orb {
            Orb(preferences: data, create: {
                let config = WKWebViewConfiguration()
                config.websiteDataStore = .nonPersistent()
                return WKWebView(frame: .zero, configuration: config)
            }, send: { _, name, payload in payloads[name] = payload },
               visibility: { visibility.append($0) }, changed: { edits += 1 },
               copy: { copies.append($0); return true }, dispose: { _ in disposed += 1 })
        }
        let orb = makeOrb(["fontScale": Double.infinity, "width": 0, "height": -1, "x": 100])
        precondition(orb.preferences["x"] == nil && orb.preferences["width"] as? Int == 300)
        precondition(orb.preferences["height"] as? Int == 150)
        orb.receive(["type": "articles", "fresh": [["raw": "隔离内容"]]])
        orb.show()
        guard let first = orb.view else { fatalError("Missing web view") }
        precondition(!orb.visible && visibility.isEmpty)
        orb.failed(first)
        precondition(first.window == nil && orb.view == nil && disposed == 1)
        orb.show()
        orb.ready(first)
        precondition(!orb.visible)
        guard let web = orb.view, let window = web.window as? NSPanel else { fatalError("Missing panel") }
        orb.ready(web)
        precondition(orb.visible && visibility.last == true && window.isVisible)
        precondition(window.level == .floating && window.styleMask.contains(.nonactivatingPanel))
        precondition(!window.isOpaque && !window.hidesOnDeactivate && window.contentView?.layer?.mask != nil)
        precondition((payloads["orb:cards"]?["items"] as? [Record])?.count == 1)
        precondition(payloads["orb:status"]?["modelRunning"] as? Bool == false)
        precondition(payloads["orb:font"]?["scale"] as? Double == 1)
        precondition(payloads["orb:layout"]?["statusHeight"] as? CGFloat == 46)
        _ = try orb.request("orb:expanded", [true])
        precondition(window.frame.height == 196 && window.frame.width == 374)
        let result = try orb.request("orb:copy-text", ["独立剪贴板"])
        precondition(result["ok"] as? Bool == true && copies == ["独立剪贴板"])
        precondition((try? orb.request("orb:copy-text", [""])) == nil)
        precondition((try? orb.request("orb:expanded", [1])) == nil)
        precondition((try? orb.request("orb:font-step", [true])) == nil)
        precondition((try? orb.request("settings:get", [])) == nil)
        for _ in 0..<10 { _ = try orb.request("orb:font-step", [1]) }
        precondition(edits == 10 && payloads["orb:font"]?["atMax"] as? Bool == true)
        let saved = orb.preferences
        precondition(saved["fontScale"] as? Double == 2 && saved["x"] != nil && saved["y"] != nil)
        orb.receive(["type": "status", "running": true])
        _ = try orb.request("orb:restore", [])
        precondition(orb.running && !orb.visible && visibility.last == false && web.window == nil)
        precondition((try? orb.request("orb:copy-text", ["stale"])) == nil)
        orb.show()
        guard let next = orb.view else { fatalError("Cannot reopen panel") }
        orb.failed(web)
        orb.ready(next)
        precondition(orb.visible && (payloads["orb:cards"]?["items"] as? [Record])?.count == 1)
        _ = try orb.request("orb:mark-read", [])
        precondition((payloads["orb:cards"]?["items"] as? [Record])?.isEmpty == true)
        let transitions = visibility.count
        orb.close()
        orb.show()
        precondition(disposed == 3 && orb.view == nil && visibility.count == transitions)
        let restarted = makeOrb(saved)
        precondition(NSDictionary(dictionary: saved).isEqual(to: restarted.preferences))
        restarted.close()
    }
}
