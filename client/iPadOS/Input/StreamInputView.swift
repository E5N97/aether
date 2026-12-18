import GameController
import QuartzCore
import SwiftUI
import UIKit

/// The stream surface: shows the video (one subclass per renderer, below) and turns every iPad
/// input into PC input.
///
/// - Trackpad / mouse: the system pointer is hidden and an arrow is drawn at the same spot in the
///   same frame (the PC's capture carries no cursor), while its position goes to the PC.
///   Clicks arrive as indirect-pointer touches carrying the button mask: left, right, middle.
/// - Two-finger trackpad scroll and mouse wheels: smooth scrolling with momentum.
/// - Finger / Pencil on the glass: move there and hold the left button.
/// - Magic Keyboard: every key as a USB HID usage; the PC applies its own layout. ⌘ and Ctrl
///   swap by default, so ⌘C / ⌘V / ⌘Z do what an iPad user expects.
class StreamUIView: UIView, UIPointerInteractionDelegate {
    var onPresented: (@Sendable (FrameTiming, CFTimeInterval) -> Void)?
    /// Built on first use, after `onPresented` is set.
    private(set) lazy var renderer: (any FrameSink)? = makeRenderer()
    /// The subclass's renderer for its layer.
    func makeRenderer() -> (any FrameSink)? { nil }
    private var link: CADisplayLink?

    weak var pipeline: StreamPipeline?
    /// This window's session. Shortcuts act on it, not on whichever window iPadOS thinks is key:
    /// with two sessions open, ⌥⌘W used to close the wrong one (or none).
    weak var sessionCenter: SessionCenter?
    private var sc: SessionCenter { sessionCenter ?? KeyWindow.state.center }
    var swapCommandControl = true
    /// No stream on screen (connecting, or the PC dropped): the iPad keeps its own pointer.
    var streamActive = false { didSet { if streamActive != oldValue { pointer?.invalidate() } } }
    private var pointer: UIPointerInteraction?

    /// Windows paints its own cursor into the video during a window drag: ours would show twice.
    var windowsDrawsCursor = false {
        didSet {
            guard windowsDrawsCursor else { return }
            // At once: Core Animation would otherwise fade it out, a grey arrow trailing the drag.
            CATransaction.begin(); CATransaction.setDisableActions(true)
            cursor.isHidden = true
            CATransaction.commit()
        }
    }
    private let cursor = CAShapeLayer()
    private var pointerTouch: UITouch?
    private var heldButtons: Set<UInt32> = []
    private var heldKeys: [UIKeyboardHIDUsage: UInt32] = [:]
    private var lastScroll = CGPoint.zero
    private var scrollVelocity = CGPoint.zero
    private var momentum: CADisplayLink?
    /// Pointer locked to the stream (iPadOS granted the lock): raw GCMouse input, PC-drawn cursor.
    private(set) var pointerLocked = false
    /// Where the PC cursor is, 0..1, while locked.
    private var lockedPos = CGPoint(x: 0.5, y: 0.5)
    private var lockObserver: NSObjectProtocol?
    private var mouseObserver: NSObjectProtocol?

    override init(frame: CGRect) {
        super.init(frame: frame)
        isMultipleTouchEnabled = true
        let pi = UIPointerInteraction(delegate: self)
        addInteraction(pi)
        pointer = pi
        addGestureRecognizer(UIHoverGestureRecognizer(target: self, action: #selector(hovered(_:))))
        let scroll = UIPanGestureRecognizer(target: self, action: #selector(scrolled(_:)))
        scroll.allowedScrollTypesMask = .all
        scroll.allowedTouchTypes = []          // scroll events only, never fingers
        addGestureRecognizer(scroll)
        setUpCursor()
        lockObserver = NotificationCenter.default.addObserver(
            forName: UIPointerLockState.didChangeNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.updatePointerLock() }
        }
        mouseObserver = NotificationCenter.default.addObserver(forName: .GCMouseDidConnect, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { if self?.pointerLocked == true { self?.attachMice() } }
        }
    }

    // MARK: pointer lock

    func updatePointerLock() {
        let locked = window?.windowScene?.pointerLockState?.isLocked ?? false
        guard locked != pointerLocked else { return }
        pointerLocked = locked
        if locked {
            if !cursor.isHidden {
                let r = videoRect
                lockedPos = CGPoint(x: (cursor.position.x - r.minX) / r.width, y: (cursor.position.y - r.minY) / r.height)
                // Start the PC cursor where the iPad's was; relative moves take over from there.
                pipeline?.pointer(Float(lockedPos.x), Float(lockedPos.y))
            }
            CATransaction.begin(); CATransaction.setDisableActions(true)
            cursor.isHidden = true   // at once, no fade
            CATransaction.commit()
            attachMice()
        } else {
            for m in GCMouse.mice() { detach(m) }
            setButtons([])
        }
        pipeline?.setHostCursor(locked)
    }

    private func attachMice() { for m in GCMouse.mice() { attach(m) } }

    private func attach(_ mouse: GCMouse) {
        guard let input = mouse.mouseInput else { return }
        input.mouseMovedHandler = { [weak self] _, dx, dy in
            MainActor.assumeIsolated { self?.moveLocked(dx: CGFloat(dx), dy: CGFloat(-dy)) }
        }
        let buttons: [(GCControllerButtonInput?, UInt32)] =
            [(input.leftButton, 0), (input.rightButton, 1), (input.middleButton, 2)]
            + (input.auxiliaryButtons ?? []).prefix(2).enumerated().map { ($1, UInt32(3 + $0)) }
        for (b, n) in buttons {
            b?.pressedChangedHandler = { [weak self] _, _, pressed in
                MainActor.assumeIsolated {
                    guard let self else { return }
                    var want = self.heldButtons
                    if pressed { want.insert(n) } else { want.remove(n) }
                    self.setButtons(want)
                }
            }
        }
        input.scroll.valueChangedHandler = { [weak self] _, x, y in
            MainActor.assumeIsolated { self?.pipeline?.scroll(Float(x), Float(y)) }
        }
    }

    private func detach(_ mouse: GCMouse) {
        guard let input = mouse.mouseInput else { return }
        input.mouseMovedHandler = nil
        input.scroll.valueChangedHandler = nil
        for b in [input.leftButton, input.rightButton, input.middleButton] + (input.auxiliaryButtons ?? []) {
            b?.pressedChangedHandler = nil
        }
    }

    /// Raw counts → relative PC mouse movement. Windows then applies its own pointer speed and
    /// acceleration, exactly as for a mouse plugged into the PC: consistent, with natural weight.
    /// (Computing acceleration here from individual events made the cursor jittery: trackpad
    /// events arrive unevenly, so per-event speed is noise.)
    private func moveLocked(dx: CGFloat, dy: CGFloat) {
        let s = CGFloat(UserDefaults.standard.object(forKey: "pointerSpeed") as? Double ?? 1.0)
        pipeline?.pointerDelta(Float(dx * s), Float(dy * s))
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        link?.invalidate()
        guard let window else {
            releaseAll()
            return
        }
        layer.contentsScale = window.screen.nativeScale  // 1:1 pixels on the XDR panel
        setNeedsLayout()
        let l = CADisplayLink(target: self, selector: #selector(tick))
        l.preferredFrameRateRange = CAFrameRateRange(minimum: 120, maximum: 120, preferred: 120)
        l.add(to: .main, forMode: .common)
        link = l
        DispatchQueue.main.async { [weak self] in
            _ = self?.becomeFirstResponder()
            // iPadOS built the menu bar from whatever had focus before the session opened, and only
            // rebuilt it on a resize or app switch: until then its menus opened empty.
            UIMenuSystem.main.setNeedsRebuild()
        }
    }

    @objc private func tick(_ link: CADisplayLink) {}

    // MARK: pointer position

    /// Where the video sits in the view: the same aspect fit the renderer does, of what it shows
    /// (the video layer's presentation size once it has one, else the stream's pixel size).
    private var videoRect: CGRect {
        guard let v = renderer?.displaySize ?? pipeline?.videoSize, v.width > 0, v.height > 0 else { return bounds }
        let s = min(bounds.width / v.width, bounds.height / v.height)
        let size = CGSize(width: v.width * s, height: v.height * s)
        return CGRect(x: (bounds.width - size.width) / 2, y: (bounds.height - size.height) / 2,
                      width: size.width, height: size.height)
    }

    private func movePointer(to p: CGPoint) {
        let r = videoRect
        let x = min(max((p.x - r.minX) / r.width, 0), 1)
        let y = min(max((p.y - r.minY) / r.height, 0), 1)
        pipeline?.pointer(Float(x), Float(y))
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        cursor.position = CGPoint(x: r.minX + x * r.width, y: r.minY + y * r.height)
        cursor.isHidden = windowsDrawsCursor
        CATransaction.commit()
    }

    @objc private func hovered(_ g: UIHoverGestureRecognizer) {
        switch g.state {
        case .began, .changed: if !pointerLocked { movePointer(to: g.location(in: self)) }
        default: break
        }
    }

    func pointerInteraction(_ interaction: UIPointerInteraction, styleFor region: UIPointerRegion) -> UIPointerStyle? {
        streamActive ? .hidden() : nil   // our arrow replaces the iPad's round pointer while streaming
    }

    private func setUpCursor() {
        // Classic arrow, tip at (0, 0).
        let p = UIBezierPath()
        p.move(to: .zero)
        p.addLine(to: CGPoint(x: 0, y: 17))
        p.addLine(to: CGPoint(x: 4.2, y: 13))
        p.addLine(to: CGPoint(x: 7, y: 19.5))
        p.addLine(to: CGPoint(x: 9.6, y: 18.4))
        p.addLine(to: CGPoint(x: 6.9, y: 12.1))
        p.addLine(to: CGPoint(x: 12.4, y: 12.1))
        p.close()
        cursor.path = p.cgPath
        cursor.fillColor = UIColor.white.cgColor
        cursor.strokeColor = UIColor.black.cgColor
        cursor.lineWidth = 1.2
        cursor.lineJoin = .round
        cursor.anchorPoint = .zero
        cursor.bounds = CGRect(x: 0, y: 0, width: 13, height: 20)
        cursor.shadowColor = UIColor.black.cgColor
        cursor.shadowOpacity = 0.35
        cursor.shadowRadius = 1.5
        cursor.shadowOffset = CGSize(width: 0, height: 1)
        cursor.zPosition = 10
        cursor.isHidden = true
        layer.addSublayer(cursor)
    }

    // MARK: clicks and touches

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        // Released at the top edge: a click on the stream gives the pointer back to the PC (and stays here).
        if sc.edgeReleased, touches.contains(where: { $0.type == .indirectPointer }) {
            sc.edgeReleased = false
            return
        }
        if !isFirstResponder { _ = becomeFirstResponder() }
        guard pointerTouch == nil, let t = touches.first, !(pointerLocked && t.type == .indirectPointer) else { return }
        stopMomentum()
        pointerTouch = t
        movePointer(to: t.location(in: self))
        updateButtons(t, event)
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let t = pointerTouch, touches.contains(t) else { return }
        movePointer(to: t.location(in: self))
        updateButtons(t, event)
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) { endPointerTouch(touches) }
    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) { endPointerTouch(touches) }

    private func endPointerTouch(_ touches: Set<UITouch>) {
        guard let t = pointerTouch, touches.contains(t) else { return }
        pointerTouch = nil
        setButtons([])
    }

    private func updateButtons(_ t: UITouch, _ event: UIEvent?) {
        var want: Set<UInt32> = [0]
        if t.type == .indirectPointer, let m = event?.buttonMask, !m.isEmpty {
            want = []
            if m.contains(.primary) { want.insert(0) }
            if m.contains(.secondary) { want.insert(1) }
            if m.contains(.button(3)) { want.insert(2) }
            if m.contains(.button(4)) { want.insert(3) }
            if m.contains(.button(5)) { want.insert(4) }
        }
        setButtons(want)
    }

    private func setButtons(_ want: Set<UInt32>) {
        for b in want.subtracting(heldButtons).sorted() { pipeline?.button(b, down: true) }
        for b in heldButtons.subtracting(want).sorted() { pipeline?.button(b, down: false) }
        heldButtons = want
    }

    // MARK: scrolling

    @objc private func scrolled(_ g: UIPanGestureRecognizer) {
        switch g.state {
        case .began:
            stopMomentum()
            lastScroll = .zero
        case .changed:
            let t = g.translation(in: self)
            sendScroll(CGPoint(x: t.x - lastScroll.x, y: t.y - lastScroll.y))
            lastScroll = t
        case .ended:
            scrollVelocity = g.velocity(in: self)
            startMomentum()
        default:
            break
        }
    }

    /// Natural scrolling: content follows the fingers. Wheel +y = content down; +x = reveal right.
    private func sendScroll(_ d: CGPoint) {
        guard d != .zero else { return }
        pipeline?.scroll(Float(-d.x), Float(d.y))
    }

    private func startMomentum() {
        guard hypot(scrollVelocity.x, scrollVelocity.y) > 150 else { return }
        let l = CADisplayLink(target: self, selector: #selector(momentumTick(_:)))
        l.preferredFrameRateRange = CAFrameRateRange(minimum: 60, maximum: 120, preferred: 120)
        l.add(to: .main, forMode: .common)
        momentum = l
    }

    @objc private func momentumTick(_ l: CADisplayLink) {
        let dt = max(l.targetTimestamp - l.timestamp, 1.0 / 120)
        sendScroll(CGPoint(x: scrollVelocity.x * dt, y: scrollVelocity.y * dt))
        let decay = pow(0.94, dt * 120)   // ≈ UIScrollView's normal deceleration
        scrollVelocity = CGPoint(x: scrollVelocity.x * decay, y: scrollVelocity.y * decay)
        if hypot(scrollVelocity.x, scrollVelocity.y) < 25 { stopMomentum() }
    }

    private func stopMomentum() {
        momentum?.invalidate()
        momentum = nil
    }

    // MARK: keyboard

    override var canBecomeFirstResponder: Bool { true }

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        let rest = presses.filter { !key($0, down: true) }
        if !rest.isEmpty { super.pressesBegan(rest, with: event) }
    }

    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        let rest = presses.filter { !key($0, down: false) }
        if !rest.isEmpty { super.pressesEnded(rest, with: event) }
    }

    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        let rest = presses.filter { !key($0, down: false) }
        if !rest.isEmpty { super.pressesCancelled(rest, with: event) }
    }

    /// Keys of Aether's own shortcuts, held until released (never sent to the PC).
    private var swallowed: Set<UIKeyboardHIDUsage> = []

    /// Aether's shortcuts. This view is first responder and takes every key for the PC, so the
    /// menu bar's key commands never see them: catch them here first.
    private func shortcut(_ k: UIKey) -> (() -> Void)? {
        let m = k.modifierFlags.intersection([.command, .alternate, .control, .shift])
        let c = sc
        // (⌘⎋ is iPadOS's Game Mode shortcut, so the controls are ⌥⌘C.)
        guard m == [.command, .alternate] else { return nil }
        switch k.keyCode {
        case .keyboardC: return { c.controlsRequest += 1 }
        case .keyboardO: return { c.orbRequest += 1 }
        case .keyboardH: return { withAnimation(.smooth) { c.showHUD.toggle() } }
        case .keyboardI: return {
            withAnimation(.bouncy(duration: 0.45)) { c.hudExpanded.toggle(); if c.hudExpanded { c.showHUD = true } }
        }
        case .keyboardP: return { c.capturePointer.toggle() }
        case .keyboardF: return { withAnimation(.smooth(duration: 0.3)) { c.fullScreen.toggle() } }
        case .keyboardW: return { c.disconnectRequest += 1 }
        case .keyboardDeleteOrBackspace: return { [weak self] in self?.pipeline?.secureAttention() }
        default: return nil
        }
    }

    /// The same shortcuts as key commands that win over iPadOS's own menu (⌥⌘H is Hide Others,
    /// ⌥⌘W Close All): without priority the system takes them and they never arrive here.
    /// Built once with fixed titles: iPadOS rebuilds the menu bar whenever this list changes, and
    /// a fresh list on every query (titles following state) kept it rebuilding, so its menus
    /// opened empty or flickered while a session was on screen.
    override var keyCommands: [UIKeyCommand]? { Self.sessionCommands }

    private static let sessionCommands: [UIKeyCommand] = {
        let items: [(String, String, String)] = [
            ("c", "Show / Hide Controls", "slider.horizontal.3"),
            ("o", "Show ⋯ Button", "ellipsis.circle"),
            ("i", "Show / Hide Statistics", "gauge.with.dots.needle.67percent"),
            ("h", "Show / Hide Latency Pill", "capsule"),
            ("p", "Capture / Release Pointer", "cursorarrow"),
            ("f", "Full Screen / Menu Bar", "arrow.up.left.and.arrow.down.right"),
            ("w", "Disconnect", "power"),
            ("\u{8}", "Ctrl + Alt + Del on the PC", "lock.shield"),
        ]
        return items.map { letter, title, symbol in
            // Titled, so holding ⌘ lists them in iPadOS's shortcut overlay.
            let k = UIKeyCommand(title: title, image: UIImage(systemName: symbol), action: #selector(StreamUIView.aetherShortcut(_:)),
                                 input: letter, modifierFlags: [.command, .alternate])
            k.discoverabilityTitle = title
            k.wantsPriorityOverSystemBehavior = true
            return k
        }
    }()

    @objc private func aetherShortcut(_ command: UIKeyCommand) {
        let c = sc
        switch command.input {
        case "c": c.controlsRequest += 1
        case "o": c.orbRequest += 1
        case "h": withAnimation(.smooth) { c.showHUD.toggle() }
        case "i": withAnimation(.bouncy(duration: 0.45)) { c.hudExpanded.toggle(); if c.hudExpanded { c.showHUD = true } }
        case "p": c.capturePointer.toggle()
        case "f": withAnimation(.smooth(duration: 0.3)) { c.fullScreen.toggle() }
        case "w": c.disconnectRequest += 1
        case "\u{8}": pipeline?.secureAttention()
        default: break
        }
    }

    /// Send one key; true if it was a keyboard key (and so handled here).
    /// iPadOS's own ⌘-hold overlay never appears while this view takes every key for the PC,
    /// so Aether shows its own: ⌘ held alone for a moment lists the session shortcuts; any other
    /// key (⌘C going to the PC) or letting go hides it.
    private var hintTimer: DispatchWorkItem?

    private func commandHold(_ k: UIKey, down: Bool) {
        let c = sc
        let isCommand = k.keyCode == .keyboardLeftGUI || k.keyCode == .keyboardRightGUI
        let isOption = k.keyCode == .keyboardLeftAlt || k.keyCode == .keyboardRightAlt
        hintTimer?.cancel()
        hintTimer = nil
        if down, isCommand, k.modifierFlags.intersection([.alternate, .control, .shift]).isEmpty {
            let work = DispatchWorkItem { withAnimation(.smooth(duration: 0.3)) { c.shortcutHints = true } }
            hintTimer = work
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.7, execute: work)
            return
        }
        // ⌥ joining (or leaving) the held ⌘ keeps the list up: the user is reaching for ⌥⌘ + letter.
        if isOption { return }
        if c.shortcutHints { withAnimation(.smooth(duration: 0.25)) { c.shortcutHints = false } }
    }
    private func key(_ press: UIPress, down: Bool) -> Bool {
        guard let k = press.key else { return false }
        commandHold(k, down: down)
        if down, let action = shortcut(k) {
            swallowed.insert(k.keyCode)
            action()
            return true
        }
        if !down, swallowed.remove(k.keyCode) != nil { return true }
        if down, k.keyCode == .keyboardV, isPasteChord(k.modifierFlags) {
            // ⌘V (or Ctrl+V with ⌘ not swapped) that iPadOS did not route to `paste(_:)`.
            if CACurrentMediaTime() - lastPasteChord < 0.3 {
                swallowed.insert(k.keyCode)   // `paste(_:)` already pasted for this press
                return true
            }
            lastPasteChord = CACurrentMediaTime()
            let usage = map(UInt32(k.keyCode.rawValue))
            heldKeys[k.keyCode] = usage
            syncThenSend([(usage, true)])
            return true
        }
        if down {
            let usage = map(UInt32(k.keyCode.rawValue))
            heldKeys[k.keyCode] = usage
            send(usage, down: true)
        } else if let usage = heldKeys.removeValue(forKey: k.keyCode) {
            send(usage, down: false)   // the same key that went down
        }
        return true
    }

    // MARK: paste (shared clipboard)

    /// Keys held back while the iPad's clipboard travels to the PC, sent in order afterwards.
    private var holding = false
    private var held: [(UInt32, Bool)] = []
    private var lastPasteChord = 0.0

    private func send(_ usage: UInt32, down: Bool) {
        if holding { held.append((usage, down)) } else { pipeline?.key(usage, down: down, modifiers: 0) }
    }

    /// The key chord that means "paste" on the PC: ⌘V when ⌘ acts as Ctrl, else Ctrl+V.
    private func isPasteChord(_ flags: UIKeyModifierFlags) -> Bool {
        let m = flags.intersection([.command, .control, .alternate])
        return swapCommandControl ? m == .command : m == .control
    }

    /// Send `keys`, first bringing the PC's clipboard up to date if the iPad copied something
    /// new; then the keys wait for the PC's ack (≈ one round trip, at most ~0.3 s for text).
    /// Keys pressed meanwhile queue behind them, so ⌘ let go early still pastes.
    private func syncThenSend(_ keys: [(UInt32, Bool)]) {
        guard !holding, let clip = sc.session?.clipboard, clip.needsSync,
              let pending = clip.readPasteboard() else {
            for (u, d) in keys { send(u, down: d) }
            return
        }
        holding = true
        held = keys
        Task { @MainActor [weak self] in
            _ = await clip.send(pending)
            self?.releaseHeld()
        }
    }

    private func releaseHeld() {
        holding = false
        let keys = held
        held = []
        for (u, d) in keys { pipeline?.key(u, down: d, modifiers: 0) }
    }

    /// ⌘V and Edit ▸ Paste arrive here as a user-initiated paste, so reading the pasteboard does
    /// not make iPadOS ask for permission. (Only while ⌘ acts as Ctrl: otherwise ⌘V is the PC's
    /// Win+V.)
    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        if action == #selector(paste(_:)) {
            return swapCommandControl && (sc.session?.clipboard.isEnabled ?? false)
        }
        return super.canPerformAction(action, withSender: sender)
    }

    override func paste(_ sender: Any?) {
        if CACurrentMediaTime() - lastPasteChord < 0.3 { return }
        lastPasteChord = CACurrentMediaTime()
        // From the keyboard, ⌘ (Ctrl on the PC) is already down; from the menu, press Ctrl too.
        let ctrlHeld = heldKeys.values.contains(0xE0) || heldKeys.values.contains(0xE4)
        let v: UInt32 = 0x19
        syncThenSend(ctrlHeld ? [(v, true), (v, false)] : [(0xE0, true), (v, true), (v, false), (0xE0, false)])
    }

    private func map(_ usage: UInt32) -> UInt32 {
        guard swapCommandControl else { return usage }
        switch usage {
        case 0xE3: return 0xE0   // left ⌘ → left Ctrl
        case 0xE7: return 0xE4   // right ⌘ → right Ctrl
        case 0xE0: return 0xE3   // left Ctrl → Windows key
        case 0xE4: return 0xE7
        default: return usage
        }
    }

    /// Nothing stays pressed on the PC when the stream goes away or loses focus.
    func releaseAll() {
        for usage in heldKeys.values { pipeline?.key(usage, down: false, modifiers: 0) }
        heldKeys.removeAll()
        setButtons([])
        pointerTouch = nil
        stopMomentum()
    }

    override func resignFirstResponder() -> Bool {
        for usage in heldKeys.values { pipeline?.key(usage, down: false, modifiers: 0) }
        heldKeys.removeAll()
        return super.resignFirstResponder()
    }
}

/// Metal: the view's own layer is the CAMetalLayer the renderer draws into.
final class MetalStreamUIView: StreamUIView {
    override class var layerClass: AnyClass { CAMetalLayer.self }
    private var metalLayer: CAMetalLayer { layer as! CAMetalLayer }

    override func makeRenderer() -> (any FrameSink)? { StreamRenderer(layer: metalLayer, onPresented: onPresented) }

    override func layoutSubviews() {
        super.layoutSubviews()
        metalLayer.drawableSize = CGSize(width: bounds.width * metalLayer.contentsScale,
                                         height: bounds.height * metalLayer.contentsScale)
    }
}

/// Video layer: an AVSampleBufferDisplayLayer under the cursor, as a sublayer so it can be
/// swapped for a fresh one if its renderer breaks for good.
final class VideoLayerStreamUIView: StreamUIView {
    override init(frame: CGRect) {
        super.init(frame: frame)
        layer.backgroundColor = UIColor.black.cgColor
        isOpaque = true
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    override func makeRenderer() -> (any FrameSink)? { VideoLayerRenderer(host: layer, onPresented: onPresented) }

    override func layoutSubviews() {
        super.layoutSubviews()
        (renderer as? VideoLayerRenderer)?.layout(frame: bounds, scale: layer.contentsScale)
    }
}

final class StreamViewController: UIViewController {
    let streamView: StreamUIView
    var capturePointer = true {
        didSet { if capturePointer != oldValue { setNeedsUpdateOfPrefersPointerLocked() } }
    }
    init(renderer: RendererKind) {
        streamView = renderer == .metal ? MetalStreamUIView() : VideoLayerStreamUIView()
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    override func loadView() { view = streamView }
    override var prefersPointerLocked: Bool { capturePointer }
    // The full-screen SessionHostingController is the one iPadOS asks; it follows the same setting.
    override var prefersHomeIndicatorAutoHidden: Bool { true }
    override var preferredScreenEdgesDeferringSystemGestures: UIRectEdge { .all }
    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        _ = streamView.becomeFirstResponder()
        streamView.updatePointerLock()
    }
}

struct StreamView: UIViewControllerRepresentable {
    var pipeline: StreamPipeline
    var center: SessionCenter?
    var swapCommandControl = true
    var capturePointer = true
    var streamActive = false
    /// Hands the renderer to the session once its layer exists.
    var onRenderer: (any FrameSink) -> Void = { _ in }
    var onPresented: (@Sendable (FrameTiming, CFTimeInterval) -> Void)?

    func makeUIViewController(context: Context) -> StreamViewController {
        // Read once per session: switching renderers mid-stream would mean a new layer and view.
        let vc = StreamViewController(renderer: .current)
        vc.streamView.onPresented = onPresented
        vc.streamView.pipeline = pipeline
        vc.streamView.sessionCenter = center
        pipeline.onWindowsCursor = { [weak v = vc.streamView] on in v?.windowsDrawsCursor = on }
        vc.streamView.swapCommandControl = swapCommandControl
        vc.streamView.streamActive = streamActive
        vc.capturePointer = capturePointer
        if let r = vc.streamView.renderer { onRenderer(r) }
        return vc
    }

    func updateUIViewController(_ vc: StreamViewController, context: Context) {
        vc.streamView.swapCommandControl = swapCommandControl
        vc.streamView.streamActive = streamActive
        vc.capturePointer = capturePointer
    }
}
