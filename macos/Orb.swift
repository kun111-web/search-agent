import AppKit
import QuartzCore
import WebKit

// All coordinates are AppKit screen points, including on mixed-density displays.
// Only the layout message uses WebKit's downward-positive y axis.
struct OrbGeometry {
    static let diameter: CGFloat = 64
    static let status: CGFloat = 46
    static let gap: CGFloat = 10

    let frame: CGRect
    let ball: CGRect
    let panel: CGRect?
    let left: Bool

    static func nearest(_ point: CGPoint, in areas: [CGRect]) -> CGRect? {
        func distance(_ rect: CGRect) -> CGFloat {
            let x = max(0, rect.minX - point.x, point.x - rect.maxX)
            let y = max(0, rect.minY - point.y, point.y - rect.maxY)
            return x * x + y * y
        }
        return areas.min { distance($0) < distance($1) }
    }

    init(area: CGRect, anchor: CGPoint?, size: CGSize, expanded: Bool,
         fixedSide: Bool? = nil, snap: Bool = false) {
        let d = Self.diameter, gap = Self.gap, status = Self.status
        let origin = anchor ?? CGPoint(x: area.maxX - d - 28, y: area.maxY - d - 140)
        func clamp(_ n: CGFloat, _ low: CGFloat, _ high: CGFloat) -> CGFloat {
            let value = max(low, min(n.rounded(), high))
            if snap && value - low <= 12 { return low }
            if snap && high - value <= 12 { return high }
            return value
        }
        let x = clamp(origin.x, area.minX, area.maxX - d)
        let y = clamp(origin.y, area.minY, area.maxY - d - status)
        ball = CGRect(x: x, y: y, width: d, height: d)
        let l = x - area.minX - gap, r = area.maxX - x - d - gap
        left = fixedSide ?? (r < size.width && r < l)
        let room = left ? l : r
        let h = expanded ? max(d, min(size.height, area.height - status)) : d
        let w = expanded ? d + gap + max(1, min(size.width, room)) : max(d, min(232, d + gap + room))
        let bottom = max(area.minY, min((y - (h - d) / 2).rounded(), area.maxY - h - status))
        frame = CGRect(x: left ? x + d - w : x, y: bottom, width: w, height: h + status)
        panel = expanded ? CGRect(x: left ? frame.minX : x + d + gap, y: bottom,
                                  width: w - d - gap, height: h) : nil
    }

    var layout: [String: Any] {
        ["side": left ? "left" : "right", "ballTop": frame.maxY - ball.maxY,
         "statusHeight": Self.status]
    }

    func hit(_ point: CGPoint) -> Bool {
        let dx = point.x - ball.midX, dy = point.y - ball.midY
        return dx * dx + dy * dy <= 32 * 32 || panel?.contains(point) == true
    }

    // The mask clips the WebKit canvas even on OS versions that paint a white
    // page behind transparent CSS. Keep it on an unflipped native container.
    func mask(badge: Bool, running: Bool) -> CGPath {
        let path = CGMutablePath()
        let top = CGRect(x: 0, y: frame.height - Self.status + 5,
                         width: frame.width, height: Self.status - 5)
        path.addRoundedRect(in: top, cornerWidth: 10, cornerHeight: 10)
        let local = ball.offsetBy(dx: -frame.minX, dy: -frame.minY)
        path.addEllipse(in: running ? local.insetBy(dx: -4, dy: -4) : local)
        if badge {
            let dot = CGRect(x: local.maxX - 21, y: local.maxY - 21, width: 20, height: 20)
            path.addEllipse(in: dot)
        }
        if let panel {
            let rect = panel.offsetBy(dx: -frame.minX, dy: -frame.minY)
            path.addRoundedRect(in: rect, cornerWidth: 12, cornerHeight: 12)
        }
        return path
    }
}

enum OrbMotion {
    case move(offset: CGPoint)
    case resize(start: CGPoint, size: CGSize, left: Bool)

    func advance(_ point: CGPoint, anchor: inout CGPoint?, size: inout CGSize) {
        switch self {
        case .move(let offset):
            anchor = CGPoint(x: point.x - offset.x, y: point.y - offset.y)
        case .resize(let start, let initial, let left):
            let dx = (point.x - start.x).rounded(), dy = (point.y - start.y).rounded()
            size.width = max(220, min(4000, initial.width + (left ? -dx : dx)))
            size.height = max(150, min(4000, initial.height - 2 * dy))
        }
    }
}

// This state survives renderer teardown. A collector reset does not mark the
// orb read, and a read acknowledgement does not mutate the archive.
struct OrbInbox {
    typealias Record = [String: Any]
    private(set) var cards: [Record] = []
    private(set) var sources: [Record] = []
    private(set) var status: Record = [
        "collect": "还没开始采集", "model": "模型没在跑",
        "collectRunning": false, "modelRunning": false, "modelWarn": false
    ]
    var running: Bool {
        status["collectRunning"] as? Bool == true || status["modelRunning"] as? Bool == true
    }

    mutating func clear() { cards.removeAll() }

    private func key(_ item: Record) -> String {
        if let raw = item["raw"] as? String, !raw.isEmpty { return raw }
        return (item["title"] as? String ?? "") + "\0" + (item["summary"] as? String ?? "")
    }

    enum Update { case cards, status }

    mutating func receive(_ event: Record) -> Update? {
        func count(_ name: String) -> Int { event[name] as? Int ?? 0 }
        switch event["type"] as? String {
        case "articles":
            guard let fresh = event["fresh"] as? [Record] else { return nil }
            var known = Set(cards.map(key))
            let added = fresh.filter { known.insert(key($0)).inserted }
            guard !added.isEmpty else { return nil }
            cards.append(contentsOf: added)
            // Match the stable descending (ts, arrival) order in limit_articles.
            cards.sort { a, b in
                let t = (a["ts"] as? NSNumber)?.uint64Value ?? 0
                let u = (b["ts"] as? NSNumber)?.uint64Value ?? 0
                if t != u { return t > u }
                return ((a["arrival"] as? NSNumber)?.uint64Value ?? 0) >
                    ((b["arrival"] as? NSNumber)?.uint64Value ?? 0)
            }
            var counts = [String: Int]()
            cards = cards.filter { item in
                let id = item["originId"] as? String ?? ""
                counts[id, default: 0] += 1
                return counts[id]! <= 60
            }
            return .cards
        case "sources":
            sources = event["sources"] as? [Record] ?? []
            return .cards
        case "status":
            status["collect"] = event["message"] as? String ?? ""
            status["collectRunning"] = event["running"] as? Bool == true
        case "agent-status":
            status["model"] = event["message"] as? String ?? ""
            status["modelRunning"] = event["running"] as? Bool == true
            status["modelWarn"] = event["tone"] as? String == "warn"
        case "filtering":
            let pending = count("pending"), retry = count("retry")
            if event["passthrough"] as? Bool == true {
                status["model"] = "原文透传，未进行模型筛选"
                status["modelRunning"] = true
                status["modelWarn"] = true
            } else if event["active"] as? Bool == true {
                var text = retry > 0 ? "正在重连（第 \(retry) 次）" : "正在筛 \(count("count")) 条"
                if retry == 0 && pending > 0 { text += "，还排着 \(pending) 条" }
                if let model = event["model"] as? String, !model.isEmpty { text += " · \(model)" }
                status["model"] = text
                status["modelRunning"] = true
                status["modelWarn"] = retry > 0
            } else if status["modelWarn"] as? Bool != true {
                let judged = event["judged"] as? Int ?? count("screened")
                status["model"] = pending > 0 ? "还排着 \(pending) 条待筛" : "筛完了，等新内容（这轮已判 \(judged) 条）"
            }
        default:
            return nil
        }
        return .status
    }
}

@MainActor
private final class OrbPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }
    var onClose: (() -> Void)?
    override func performClose(_ sender: Any?) { onClose?() }
}

@MainActor
final class Orb: NSObject {
    typealias Record = [String: Any]
    private let create: () -> WKWebView
    private let send: (WKWebView, String, Record) -> Void
    private let visibility: (Bool) -> Void
    private let changed: () -> Void
    private let copyText: (String) -> Bool
    private let dispose: (WKWebView) -> Void
    private var inbox = OrbInbox()
    private var size: CGSize
    private var font: Int
    private var anchor: CGPoint?
    private var panel: OrbPanel?
    private var geometry: OrbGeometry?
    private var pressed: CGPoint?
    private var motion: OrbMotion?
    private var monitors: [Any] = []
    private var pending: DispatchWorkItem?
    private var cardsDirty = false
    private var statusDirty = false
    private var expanded = false
    private var closed = false
    private(set) var visible = false
    private(set) var view: WKWebView?
    var running: Bool { inbox.running }

    var preferences: Record {
        var data: Record = ["width": Int(size.width), "height": Int(size.height),
                            "fontScale": Double(font) / 100]
        if let anchor {
            data["x"] = anchor.x
            data["y"] = anchor.y
        }
        return data
    }

    init(preferences: Record, create: @escaping () -> WKWebView,
         send: @escaping (WKWebView, String, Record) -> Void,
         visibility: @escaping (Bool) -> Void, changed: @escaping () -> Void,
         copy: @escaping (String) -> Bool, dispose: @escaping (WKWebView) -> Void = { _ in }) {
        func number(_ key: String) -> CGFloat? {
            guard let n = preferences[key] as? NSNumber,
                  CFGetTypeID(n) != CFBooleanGetTypeID(), n.doubleValue.isFinite else { return nil }
            return CGFloat(n.doubleValue)
        }
        func dimension(_ key: String, _ floor: CGFloat, _ fallback: CGFloat) -> CGFloat {
            let n = number(key) ?? 0
            return n == 0 ? fallback : min(4000, max(floor, n.rounded()))
        }
        size = CGSize(width: dimension("width", 220, 300), height: dimension("height", 150, 260))
        let scale = number("fontScale") ?? 1
        font = scale == 0 ? 100 : Int((min(2, max(0.85, scale)) * 100).rounded())
        if let x = number("x"), let y = number("y"), abs(x) <= 1_000_000, abs(y) <= 1_000_000 {
            anchor = CGPoint(x: x, y: y)
        }
        self.create = create
        self.send = send
        self.visibility = visibility
        self.changed = changed
        self.copyText = copy
        self.dispose = dispose
        super.init()
    }

    func show() {
        guard !closed, view == nil else { return }
        let window = OrbPanel(contentRect: CGRect(x: 0, y: 0, width: 232, height: 110),
                              styleMask: [.borderless, .nonactivatingPanel],
                              backing: .buffered, defer: false)
        window.level = .floating
        window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        window.isFloatingPanel = true
        window.isMovable = false
        window.hidesOnDeactivate = false
        window.isReleasedWhenClosed = false
        window.isOpaque = false
        window.hasShadow = false
        window.backgroundColor = .clear
        window.ignoresMouseEvents = true
        window.acceptsMouseMovedEvents = true
        window.onClose = { [weak self] in self?.restore() }
        let host = NSView(frame: window.frame)
        host.wantsLayer = true
        window.contentView = host
        let web = create()
        web.underPageBackgroundColor = .clear
        web.frame = host.bounds
        web.autoresizingMask = [.width, .height]
        host.addSubview(web)
        panel = window
        view = web
    }

    func ready(_ web: WKWebView) {
        guard web === view, !visible, let panel else { return }
        guard !NSScreen.screens.isEmpty else { failed(web); return }
        visible = true
        arrange()
        statusDirty = true
        cardsDirty = true
        flush()
        sendFont()
        observe(panel)
        panel.orderFrontRegardless()
        visibility(true)
    }

    func failed(_ web: WKWebView) {
        guard web === view else { return }
        restore()
    }

    func restore() {
        guard view != nil else { return }
        dismantle()
        visibility(false)
    }

    func close() {
        closed = true
        dismantle()
    }

    private func dismantle() {
        let old = view
        visible = false
        view = nil
        pending?.cancel()
        pending = nil
        NotificationCenter.default.removeObserver(self)
        for monitor in monitors { NSEvent.removeMonitor(monitor) }
        monitors.removeAll()
        motion = nil
        pressed = nil
        geometry = nil
        expanded = false
        panel?.orderOut(nil)
        if let old {
            old.stopLoading()
            dispose(old)
            old.removeFromSuperview()
        }
        panel?.close()
        panel = nil
    }

    func receive(_ event: Record) {
        guard !closed, let update = inbox.receive(event), visible else { return }
        switch update {
        case .cards: cardsDirty = true
        case .status: statusDirty = true
        }
        guard pending == nil else { return }
        let work = DispatchWorkItem { [weak self] in self?.flush() }
        pending = work
        DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(55), execute: work)
    }

    private func flush() {
        pending = nil
        guard visible, let view else { return }
        if statusDirty || cardsDirty { updateMask() }
        if statusDirty {
            statusDirty = false
            send(view, "orb:status", inbox.status)
        }
        if cardsDirty {
            cardsDirty = false
            send(view, "orb:cards", ["items": inbox.cards, "sources": inbox.sources])
        }
    }

    private func sendFont() {
        guard let view else { return }
        send(view, "orb:font", ["scale": Double(font) / 100, "atMin": font <= 85, "atMax": font >= 200])
    }

    private func updateMask() {
        guard let host = panel?.contentView, let geometry else { return }
        let mask = CAShapeLayer()
        mask.frame = host.bounds
        mask.contentsScale = panel?.backingScaleFactor ?? 1
        mask.path = geometry.mask(badge: !inbox.cards.isEmpty, running: inbox.running)
        host.layer?.mask = mask
    }

    private func arrange(cursor: CGPoint? = nil, snap: Bool = false) {
        guard visible, let panel, let view else { return }
        let screens = NSScreen.screens
        let target = cursor ?? anchor.map { CGPoint(x: $0.x + 32, y: $0.y + 32) }
        let nearest = target.flatMap { OrbGeometry.nearest($0, in: screens.map(\.visibleFrame)) }
        guard let area = nearest ?? NSScreen.main?.visibleFrame ?? screens.first?.visibleFrame else { return }
        var fixed: Bool?
        if case let .resize(_, _, left) = motion { fixed = left }
        let g = OrbGeometry(area: area, anchor: anchor, size: size, expanded: expanded,
                            fixedSide: fixed, snap: snap)
        let old = geometry
        anchor = g.ball.origin
        geometry = g
        if panel.frame != g.frame { panel.setFrame(g.frame, display: true) }
        if old?.frame.size != g.frame.size || old?.left != g.left ||
            old.map({ $0.ball.maxY - $0.frame.maxY }) != g.ball.maxY - g.frame.maxY {
            updateMask()
            send(view, "orb:layout", g.layout)
        }
        hitTest(NSEvent.mouseLocation)
    }

    // Ignoring mouse events is window-wide on macOS. Observe movement in both
    // this process and the app beneath the transparent area. No idle polling.
    private func observe(_ window: OrbPanel) {
        let center = NotificationCenter.default
        center.addObserver(self, selector: #selector(displayChanged(_:)),
                           name: NSApplication.didChangeScreenParametersNotification, object: nil)
        center.addObserver(self, selector: #selector(backingChanged(_:)),
                           name: NSWindow.didChangeBackingPropertiesNotification, object: window)
        center.addObserver(self, selector: #selector(interrupted(_:)),
                           name: NSWindow.didResignKeyNotification, object: window)
        center.addObserver(self, selector: #selector(interrupted(_:)),
                           name: NSApplication.didResignActiveNotification, object: nil)
        let events: NSEvent.EventTypeMask = [.mouseMoved, .leftMouseDown, .leftMouseDragged, .leftMouseUp]
        if let monitor = NSEvent.addLocalMonitorForEvents(matching: events, handler: { [weak self] event in
            self?.track(event)
            return event
        }) { monitors.append(monitor) }
        if let monitor = NSEvent.addGlobalMonitorForEvents(matching: [.mouseMoved, .leftMouseUp], handler: {
            [weak self] event in
            guard let self else { return }
            if event.type == .leftMouseUp { self.finishMotion() }
            self.hitTest(NSEvent.mouseLocation)
        }) { monitors.append(monitor) }
    }

    @objc private func displayChanged(_ notification: Notification) {
        finishMotion()
        arrange()
    }

    @objc private func backingChanged(_ notification: Notification) {
        updateMask()
    }

    @objc private func interrupted(_ notification: Notification) {
        finishMotion()
    }

    private func track(_ event: NSEvent) {
        guard visible, let panel else { return }
        let point = event.window?.convertPoint(toScreen: event.locationInWindow) ?? NSEvent.mouseLocation
        switch event.type {
        case .leftMouseDown:
            if event.window === panel { pressed = point }
        case .leftMouseDragged:
            if let motion {
                motion.advance(point, anchor: &anchor, size: &size)
                if case .move = motion { arrange(cursor: point) } else { arrange() }
            }
        case .leftMouseUp:
            finishMotion()
        case .mouseMoved:
            if pressed != nil && NSEvent.pressedMouseButtons & 1 == 0 { finishMotion() }
        default: break
        }
        hitTest(point)
    }

    private func hitTest(_ point: CGPoint) {
        guard visible, let panel, let geometry else { return }
        let ignore = pressed == nil && motion == nil && !geometry.hit(point)
        if panel.ignoresMouseEvents != ignore { panel.ignoresMouseEvents = ignore }
    }

    private func finishMotion() {
        pressed = nil
        if let current = motion {
            motion = nil
            if case .move = current { arrange(snap: true) } else { arrange() }
            changed()
        }
        hitTest(NSEvent.mouseLocation)
    }

    func request(_ channel: String, _ args: [Any]) throws -> Record {
        let invalid = NSError(domain: "SearchAgent.Orb", code: 1,
                              userInfo: [NSLocalizedDescriptionKey: "悬浮球未打开或操作无效"])
        guard visible, let geometry else { throw invalid }
        switch channel {
        case "orb:restore" where args.isEmpty:
            restore()
        case "orb:mark-read" where args.isEmpty:
            inbox.clear()
            cardsDirty = true
            pending?.cancel()
            flush()
        case "orb:expanded", "orb:interactive":
            guard args.count == 1, let flag = args[0] as? NSNumber,
                  CFGetTypeID(flag) == CFBooleanGetTypeID() else { throw invalid }
            if channel == "orb:expanded" {
                expanded = flag.boolValue
                arrange()
            }
            hitTest(NSEvent.mouseLocation)
        case "orb:font-step":
            guard args.count == 1, let n = args[0] as? NSNumber,
                  CFGetTypeID(n) != CFBooleanGetTypeID(), abs(n.doubleValue) == 1 else { throw invalid }
            font = max(85, min(200, font + 15 * n.intValue))
            sendFont()
            changed()
        case "orb:copy-text":
            guard args.count == 1, let text = args[0] as? String,
                  !text.isEmpty, text.utf8.count <= 4 * 1024 * 1024 else { throw invalid }
            return ["ok": copyText(text)]
        case "orb:drag-start", "orb:resize-start":
            guard args.isEmpty else { throw invalid }
            // A fast click can release before WebKit delivers pointerdown.
            guard let point = pressed else { break }
            if channel == "orb:drag-start" {
                motion = .move(offset: CGPoint(x: point.x - geometry.ball.minX, y: point.y - geometry.ball.minY))
            } else if expanded {
                motion = .resize(start: point, size: size, left: geometry.left)
            }
        case "orb:drag-end", "orb:resize-end":
            guard args.isEmpty else { throw invalid }
            finishMotion()
        default:
            throw invalid
        }
        return ["ok": true]
    }
}
