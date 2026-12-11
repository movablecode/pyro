//! App-owned system clipboard (bug-01).
//!
//! One [`AppClipboard`] lives for the whole app lifetime (a `PyroApp` field).
//! Why not a fresh `arboard::Clipboard::new()` per operation (the old code):
//!
//! * X11: dropping the last `arboard::Clipboard` destroys the selection-owner
//!   window and joins the server thread (arboard 3.7 `platform/linux/x11.rs`,
//!   `impl Drop for Clipboard`), so text copied in Pyro vanishes at once unless
//!   a clipboard manager happens to take it over.
//! * Wayland: winit runs as a native Wayland client, but arboard without its
//!   `wayland-data-control` feature (and GNOME/Mutter has no data-control at
//!   all) talks to the XWayland selection, which is stale/empty while a native
//!   Wayland window has focus -> `get_text` fails -> paste silently did nothing.
//!   On a Wayland display handle we therefore use `smithay-clipboard` bound to
//!   the window's own `wl_display` (the focused window's seat; same approach
//!   as alacritty), falling back to arboard if that cannot be set up.
//!
//! Every operation goes through the [`ClipboardBackend`] trait so tests can use
//! a fake. A failed read/write is remembered as a short status notice
//! ([`AppClipboard::notice`]) instead of being swallowed.

use std::cell::RefCell;
use std::time::{Duration, Instant};

/// How long a clipboard failure notice stays in the status bar.
const NOTICE_TTL: Duration = Duration::from_secs(6);

pub trait ClipboardBackend {
    fn get_text(&mut self) -> Result<String, String>;
    fn set_text(&mut self, text: &str) -> Result<(), String>;
}

/// Long-lived `arboard` clipboard (X11, Windows, macOS, and the Wayland
/// fallback).
struct ArboardBackend(arboard::Clipboard);

impl ClipboardBackend for ArboardBackend {
    fn get_text(&mut self) -> Result<String, String> {
        self.0.get_text().map_err(|e| e.to_string())
    }
    fn set_text(&mut self, text: &str) -> Result<(), String> {
        self.0.set_text(text.to_string()).map_err(|e| e.to_string())
    }
}

/// Native Wayland clipboard bound to the winit window's `wl_display`.
#[cfg(target_os = "linux")]
struct WaylandBackend(smithay_clipboard::Clipboard);

#[cfg(target_os = "linux")]
impl ClipboardBackend for WaylandBackend {
    fn get_text(&mut self) -> Result<String, String> {
        self.0.load().map_err(|e| e.to_string())
    }
    fn set_text(&mut self, text: &str) -> Result<(), String> {
        self.0.store(text.to_string());
        Ok(())
    }
}

pub struct AppClipboard {
    /// `None` until first use (headless / test runs never touch the display).
    backend: RefCell<Option<Box<dyn ClipboardBackend>>>,
    last_error: RefCell<Option<(String, Instant)>>,
}

impl AppClipboard {
    /// Lazy: the arboard backend is created on first use unless
    /// [`AppClipboard::bind_display`] installs the Wayland one earlier.
    pub fn new() -> Self {
        Self { backend: RefCell::new(None), last_error: RefCell::new(None) }
    }

    /// Test seam / explicit backend.
    // h-02b: test-only seam; gated out of the bin build.
    #[cfg(test)]
    pub fn with_backend(backend: Box<dyn ClipboardBackend>) -> Self {
        Self { backend: RefCell::new(Some(backend)), last_error: RefCell::new(None) }
    }

    /// Bind to the window system display once the event loop is running. On a
    /// Wayland display this installs the `smithay-clipboard` backend; anything
    /// else (or a failure) leaves/installs the arboard backend.
    pub fn bind_display(&self, handle: Option<winit::raw_window_handle::RawDisplayHandle>) {
        #[cfg(target_os = "linux")]
        if let Some(winit::raw_window_handle::RawDisplayHandle::Wayland(h)) = handle {
            // SAFETY: the pointer is the live `wl_display*` of the winit event
            // loop, which outlives this clipboard (both owned by the app).
            let cb = unsafe { smithay_clipboard::Clipboard::new(h.display.as_ptr()) };
            *self.backend.borrow_mut() = Some(Box::new(WaylandBackend(cb)));
            return;
        }
        let _ = handle;
    }

    fn ensure_backend(&self) -> Result<(), String> {
        let mut b = self.backend.borrow_mut();
        if b.is_none() {
            match arboard::Clipboard::new() {
                Ok(cb) => *b = Some(Box::new(ArboardBackend(cb))),
                Err(e) => return Err(format!("clipboard unavailable: {e}")),
            }
        }
        Ok(())
    }

    fn fail(&self, what: &str, err: String) -> String {
        let msg = format!("{what}: {err}");
        *self.last_error.borrow_mut() = Some((msg.clone(), Instant::now()));
        msg
    }

    /// Read text; on failure the error is also kept as a status notice.
    pub fn get_text(&self) -> Result<String, String> {
        let r = self.ensure_backend().and_then(|_| {
            self.backend.borrow_mut().as_mut().expect("backend ensured").get_text()
        });
        match r {
            Ok(t) => {
                *self.last_error.borrow_mut() = None;
                Ok(t)
            }
            Err(e) => Err(self.fail("Paste failed (clipboard empty or unreadable)", e)),
        }
    }

    /// Write text; on failure the error is also kept as a status notice.
    pub fn set_text(&self, text: &str) -> Result<(), String> {
        let r = self.ensure_backend().and_then(|_| {
            self.backend.borrow_mut().as_mut().expect("backend ensured").set_text(text)
        });
        match r {
            Ok(()) => {
                *self.last_error.borrow_mut() = None;
                Ok(())
            }
            Err(e) => Err(self.fail("Copy failed", e)),
        }
    }

    /// Current (not yet expired) failure message for the status bar.
    pub fn notice(&self) -> Option<String> {
        self.last_error
            .borrow()
            .as_ref()
            .filter(|(_, at)| at.elapsed() < NOTICE_TTL)
            .map(|(m, _)| m.clone())
    }
}

#[cfg(test)]
pub mod fake {
    use super::ClipboardBackend;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// Shared state so the test keeps a handle after the backend is boxed.
    #[derive(Default)]
    pub struct FakeState {
        pub text: Option<String>,
        pub fail_read: bool,
        pub fail_write: bool,
        pub reads: usize,
        pub writes: usize,
    }

    pub struct FakeBackend(pub Rc<RefCell<FakeState>>);

    impl ClipboardBackend for FakeBackend {
        fn get_text(&mut self) -> Result<String, String> {
            let mut s = self.0.borrow_mut();
            s.reads += 1;
            if s.fail_read {
                return Err("fake read failure".into());
            }
            s.text.clone().ok_or_else(|| "empty".to_string())
        }
        fn set_text(&mut self, text: &str) -> Result<(), String> {
            let mut s = self.0.borrow_mut();
            s.writes += 1;
            if s.fail_write {
                return Err("fake write failure".into());
            }
            s.text = Some(text.to_string());
            Ok(())
        }
    }

    pub fn fake_clipboard() -> (super::AppClipboard, Rc<RefCell<FakeState>>) {
        let st = Rc::new(RefCell::new(FakeState::default()));
        (super::AppClipboard::with_backend(Box::new(FakeBackend(st.clone()))), st)
    }
}

#[cfg(test)]
mod tests {
    use super::fake::fake_clipboard;

    #[test]
    fn roundtrip_and_failed_read_sets_notice() {
        let (cb, st) = fake_clipboard();
        cb.set_text("hello").unwrap();
        assert_eq!(cb.get_text().unwrap(), "hello");
        assert!(cb.notice().is_none());
        st.borrow_mut().fail_read = true;
        assert!(cb.get_text().is_err());
        assert!(cb.notice().unwrap().contains("Paste failed"));
        // a later success clears the notice
        st.borrow_mut().fail_read = false;
        cb.get_text().unwrap();
        assert!(cb.notice().is_none());
    }

    #[test]
    fn failed_write_sets_notice() {
        let (cb, st) = fake_clipboard();
        st.borrow_mut().fail_write = true;
        assert!(cb.set_text("x").is_err());
        assert!(cb.notice().unwrap().contains("Copy failed"));
    }
}
