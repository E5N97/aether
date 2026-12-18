import SwiftUI
import UIKit

/// Full-screen controller for a session. iPadOS asks the top-most full-screen view controller
/// whether to lock the pointer, hide the home indicator and defer edge gestures; SwiftUI's
/// `fullScreenCover` answers "no" to all three, which left the menu bar, Dock and pointer free
/// to appear over the stream. This one says yes.
final class SessionHostingController: UIHostingController<AnyView> {
    var capturePointer = true {
        didSet { if capturePointer != oldValue { setNeedsUpdateOfPrefersPointerLocked() } }
    }
    override var prefersPointerLocked: Bool { capturePointer }
    override var prefersHomeIndicatorAutoHidden: Bool { true }
    override var preferredScreenEdgesDeferringSystemGestures: UIRectEdge { .all }
    /// Full Screen hides the status bar, and the iPad's menu bar with it.
    var statusBarHidden = true {
        didSet {
            guard statusBarHidden != oldValue else { return }
            setNeedsStatusBarAppearanceUpdate()
            // The menu bar appears with the status bar: give it menus built for the session.
            UIMenuSystem.main.setNeedsRebuild()
        }
    }
    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        // A rebuild asked for while the session opens is lost the first time in an app's life (the
        // menu bar came up empty until Full Screen was toggled once): ask again once it settles.
        Self.rebuildMenus()
        for delay in [0.4, 1.2] {
            DispatchQueue.main.asyncAfter(deadline: .now() + delay) { Self.rebuildMenus() }
        }
    }
    private static func rebuildMenus() {
        UIMenuSystem.main.setNeedsRebuild()
        UIMenuSystem.main.setNeedsRevalidate()
    }
    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        UIMenuSystem.main.setNeedsRebuild()
    }
    override var prefersStatusBarHidden: Bool { statusBarHidden }
    /// iPhone: the stream is a landscape desktop, so the phone turns sideways for it.
    override var supportedInterfaceOrientations: UIInterfaceOrientationMask {
        traitCollection.userInterfaceIdiom == .phone ? .landscape : .all
    }
}

/// Presents `SessionView` in a `SessionHostingController` while `launch` is set, zooming out of
/// the host card that launched it (and back into it on disconnect).
struct SessionPresenter: UIViewControllerRepresentable {
    let launch: Launch?
    let library: HostLibrary
    /// This window's session state.
    let center: SessionCenter

    final class Coordinator {
        var presented: (id: String, vc: SessionHostingController)?
        /// Closed from inside (Disconnect) before the library cleared its launch: don't re-present.
        var closed: String?
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIViewController(context: Context) -> UIViewController {
        let anchor = UIViewController()
        anchor.view.isHidden = true
        return anchor
    }

    func updateUIViewController(_ anchor: UIViewController, context: Context) {
        let c = context.coordinator
        let capture = center.pointerLocked
        if let launch, c.presented?.id != launch.id, c.closed != launch.id {
            c.presented?.vc.dismiss(animated: false)
            let root = SessionView(host: launch.host, address: launch.address, demo: launch.demo, center: center).environment(library)
            let vc = SessionHostingController(rootView: AnyView(root))
            vc.modalPresentationStyle = .fullScreen
            vc.view.backgroundColor = .black
            vc.overrideUserInterfaceStyle = .dark   // glass over a desktop reads best dark, whatever the system look
            vc.capturePointer = capture
            center.fullScreen = true
            vc.statusBarHidden = center.fullScreen
            center.onFullScreenChange = { [weak vc] on in vc?.statusBarHidden = on }
            center.onPointerLockChange = { [weak vc] locked in vc?.capturePointer = locked }
            let id = launch.id
            let center = center
            center.onDisconnect = { [weak c, weak center] in
                guard let c, let p = c.presented, p.id == id else { return }
                p.vc.dismiss(animated: true)
                c.presented = nil
                c.closed = id
                center?.onPointerLockChange = nil
                center?.onDisconnect = nil
            }
            c.presented = (launch.id, vc)
            // The anchor may not be in a window on the very first update: present next turn.
            DispatchQueue.main.async {
                if Self.canZoom(anchor), UIAccessibility.isReduceMotionEnabled == false {
                    let options = UIViewController.Transition.ZoomOptions()
                    // Swipes belong to the PC desktop; never dismiss the session by gesture.
                    options.interactiveDismissShouldBegin = { _ in false }
                    let id = launch.host.id
                    vc.preferredTransition = .zoom(options: options) { _ in
                        MainActor.assumeIsolated { ZoomSources.shared.view(for: id) }
                    }
                } else {
                    vc.modalTransitionStyle = .crossDissolve
                }
                Self.present(vc, from: anchor, tries: 20) { [weak c, weak center] in
                    // Never shown (the window was busy, e.g. a menu still closing): release the
                    // launch so the library's buttons work again.
                    if c?.presented?.id == id { c?.presented = nil; center?.disconnectRequest += 1 }
                }
            }
        } else if launch == nil, let p = c.presented {
            center.onDisconnect = nil
            p.vc.dismiss(animated: true)
            c.presented = nil
            center.onPointerLockChange = nil
        }
        if launch == nil { c.closed = nil }
        c.presented?.vc.capturePointer = capture
    }

    /// Present once the anchor is in a window and free; a present() issued while a menu is still
    /// closing is dropped silently, which left the library thinking a session was open.
    @MainActor private static func present(_ vc: UIViewController, from anchor: UIViewController, tries: Int,
                                           failed: @escaping () -> Void) {
        if anchor.view.window != nil, anchor.presentedViewController == nil, !anchor.isBeingPresented {
            anchor.present(vc, animated: true)
            DispatchQueue.main.asyncAfter(deadline: .now() + 1) {
                if vc.presentingViewController == nil, !vc.isBeingPresented {
                    if tries > 0 { present(vc, from: anchor, tries: tries - 1, failed: failed) } else { failed() }
                }
            }
        } else if tries > 0 {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) { present(vc, from: anchor, tries: tries - 1, failed: failed) }
        } else {
            failed()
        }
    }

    /// A zoom only reads well when nothing rotates: an iPhone held upright turns sideways for
    /// the session, so it gets a cross-fade instead.
    @MainActor private static func canZoom(_ anchor: UIViewController) -> Bool {
        guard anchor.traitCollection.userInterfaceIdiom == .phone else { return true }
        return anchor.view.window?.windowScene?.effectiveGeometry.interfaceOrientation.isLandscape ?? false
    }
}
