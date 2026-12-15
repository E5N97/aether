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
    override var prefersStatusBarHidden: Bool { true }
}

/// Presents `SessionView` in a `SessionHostingController` while `launch` is set.
struct SessionPresenter: UIViewControllerRepresentable {
    let launch: Launch?
    let library: HostLibrary

    final class Coordinator {
        var presented: (id: String, vc: SessionHostingController)?
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIViewController(context: Context) -> UIViewController {
        let anchor = UIViewController()
        anchor.view.isHidden = true
        return anchor
    }

    func updateUIViewController(_ anchor: UIViewController, context: Context) {
        let c = context.coordinator
        let capture = SessionCenter.shared.capturePointer
        if let launch, c.presented?.id != launch.id {
            c.presented?.vc.dismiss(animated: false)
            let root = SessionView(host: launch.host, address: launch.address).environment(library)
            let vc = SessionHostingController(rootView: AnyView(root))
            vc.modalPresentationStyle = .fullScreen
            vc.view.backgroundColor = .black
            vc.capturePointer = capture
            c.presented = (launch.id, vc)
            // The anchor may not be in a window on the very first update: present next turn.
            DispatchQueue.main.async { anchor.present(vc, animated: true) }
        } else if launch == nil, let p = c.presented {
            p.vc.dismiss(animated: true)
            c.presented = nil
        }
        c.presented?.vc.capturePointer = capture
    }
}
