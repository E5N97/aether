//! The host's side of the shared clipboard, independent of the OS.
//!
//! A platform implements [`HostClipboard`] (Windows: `aether_host_windows::clipboard`, with
//! `AddClipboardFormatListener`; macOS later: `NSPasteboard`, polling `changeCount`). The CLI's
//! session code moves content between it and the client; echo suppression by content hash is
//! [`aether_protocol::clipboard::EchoGuard`].

pub use aether_protocol::clipboard::*;
pub use aether_protocol::control::pb::ClipItem;

/// Called with the new content whenever another app changes the system clipboard (never for
/// the implementation's own [`HostClipboard::write`]); empty when the clipboard now holds
/// nothing shareable. Runs on the implementation's thread.
pub type ChangeListener = Box<dyn Fn(Vec<ClipItem>) + Send + Sync>;

pub trait HostClipboard: Send + Sync {
    /// The clipboard now, as "text/plain" (UTF-8) and/or "image/png" items (plus "text/html"
    /// where cheap). Empty when there is nothing shareable. Blocking, but short.
    fn read(&self) -> anyhow::Result<Vec<ClipItem>>;

    /// Replace the clipboard with these items, in as many native formats as other apps need
    /// (Windows: CF_UNICODETEXT; "PNG" + CF_DIB for images). Must not be reported back
    /// through the change listener. Blocking, but short.
    fn write(&self, items: &[ClipItem]) -> anyhow::Result<()>;

    /// The files copied in Explorer or Finder, if that is what the clipboard holds.
    fn files(&self) -> Vec<std::path::PathBuf> {
        Vec::new()
    }

    /// Watch for changes by other apps (`None` stops). Only one listener at a time: the
    /// session that is streaming.
    fn set_listener(&self, listener: Option<ChangeListener>);
}
