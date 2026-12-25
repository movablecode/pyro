//! Independent OS window (`winit 0.30` + `softbuffer 0.4`) for `pyro.game`.
//!
//! Viewport calculation and scaled blitting are pure functions so they can be
//! verified headlessly in unit tests without opening a display server.

use std::num::NonZeroU32;
use std::sync::Arc;
use winit::dpi::LogicalSize;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowId};

use super::GameSurface;

/// Compute exact integer-scaled OS window logical dimensions (`Ctrl+0`/`Ctrl+2`/`Ctrl+3`).
///
/// Clamps `logical_w`, `logical_h`, and `scale` to at least `1` and uses
/// saturating multiplication so callers never produce a zero or overflowing size.
pub fn scaled_logical_size(logical_w: u32, logical_h: u32, scale: u32) -> (u32, u32) {
    let s = scale.max(1);
    (
        logical_w.max(1).saturating_mul(s),
        logical_h.max(1).saturating_mul(s),
    )
}

/// Compute aspect-ratio-preserving viewport inside `(win_w, win_h)`.
///
/// Returns `(dst_x, dst_y, dst_w, dst_h, use_nearest)`.
/// `use_nearest` is `true` when the scaled output is an exact integer multiple
/// of `(logical_w, logical_h)`.
pub fn compute_viewport(
    win_w: u32,
    win_h: u32,
    logical_w: u32,
    logical_h: u32,
) -> (u32, u32, u32, u32, bool) {
    if win_w == 0 || win_h == 0 || logical_w == 0 || logical_h == 0 {
        return (0, 0, 0, 0, true);
    }
    let scale_x = win_w as f64 / logical_w as f64;
    let scale_y = win_h as f64 / logical_h as f64;
    let scale = scale_x.min(scale_y);
    let dst_w = ((logical_w as f64 * scale).round() as u32).clamp(1, win_w);
    let dst_h = ((logical_h as f64 * scale).round() as u32).clamp(1, win_h);
    let dst_x = (win_w - dst_w) / 2;
    let dst_y = (win_h - dst_h) / 2;
    let use_nearest = dst_w >= logical_w
        && dst_h >= logical_h
        && dst_w % logical_w == 0
        && dst_h % logical_h == 0;
    (dst_x, dst_y, dst_w, dst_h, use_nearest)
}

/// Map window pixel coordinates `(px, py)` into logical game coordinates
/// inside the aspect-locked letterboxed viewport. Returns `None` when the
/// cursor falls inside the black bar margins, when coordinates are non-finite,
/// or when sizes are zero.
pub fn window_to_logical(
    px: f64,
    py: f64,
    win_w: u32,
    win_h: u32,
    logical_w: u32,
    logical_h: u32,
) -> Option<(i32, i32)> {
    if !px.is_finite() || !py.is_finite() {
        return None;
    }
    let (vx, vy, vw, vh, _) = compute_viewport(win_w, win_h, logical_w, logical_h);
    if vw == 0 || vh == 0 {
        return None;
    }
    let vx0 = vx as f64;
    let vy0 = vy as f64;
    let vx1 = (vx.saturating_add(vw)) as f64;
    let vy1 = (vy.saturating_add(vh)) as f64;
    if px < vx0 || px >= vx1 || py < vy0 || py >= vy1 {
        return None;
    }
    let max_x = (logical_w.saturating_sub(1)) as i32;
    let max_y = (logical_h.saturating_sub(1)) as i32;
    let lx = (((px - vx0) * logical_w as f64) / vw as f64).floor() as i32;
    let ly = (((py - vy0) * logical_h as f64) / vh as f64).floor() as i32;
    Some((lx.clamp(0, max_x), ly.clamp(0, max_y)))
}

#[inline]
fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
}

#[inline]
fn sample_bilinear(src: &[u32], sw: u32, sh: u32, fx: f32, fy: f32) -> u32 {
    let x0 = (fx.floor() as i32).clamp(0, sw as i32 - 1) as u32;
    let y0 = (fy.floor() as i32).clamp(0, sh as i32 - 1) as u32;
    let x1 = (x0 + 1).min(sw - 1);
    let y1 = (y0 + 1).min(sh - 1);
    let tx = (fx - x0 as f32).clamp(0.0, 1.0);
    let ty = (fy - y0 as f32).clamp(0.0, 1.0);

    let p00 = src[(y0 * sw + x0) as usize];
    let p10 = src[(y0 * sw + x1) as usize];
    let p01 = src[(y1 * sw + x0) as usize];
    let p11 = src[(y1 * sw + x1) as usize];

    let ch = |shift: u32| -> u8 {
        let top = lerp_u8(((p00 >> shift) & 0xFF) as u8, ((p10 >> shift) & 0xFF) as u8, tx);
        let bot = lerp_u8(((p01 >> shift) & 0xFF) as u8, ((p11 >> shift) & 0xFF) as u8, tx);
        lerp_u8(top, bot, ty)
    };
    ((ch(16) as u32) << 16) | ((ch(8) as u32) << 8) | (ch(0) as u32)
}

/// Blit `src` (`sw x sh`, `0x00RRGGBB`) into `dst` (`dw x dh`) preserving
/// aspect ratio with black letterbox/pillarbox bars.
pub fn blit_scaled(src: &[u32], sw: u32, sh: u32, dst: &mut [u32], dw: u32, dh: u32) {
    dst.fill(0x0000_0000);
    let (vx, vy, vw, vh, use_nearest) = compute_viewport(dw, dh, sw, sh);
    if vw == 0 || vh == 0 || src.len() < (sw as usize) * (sh as usize) {
        return;
    }
    let dw_usize = dw as usize;
    if use_nearest {
        let sx_factor = vw / sw;
        let sy_factor = vh / sh;
        for y in 0..vh {
            let src_y = (y / sy_factor).min(sh - 1) as usize;
            let dst_row = ((vy + y) as usize) * dw_usize;
            let src_row = src_y * (sw as usize);
            for x in 0..vw {
                let src_x = (x / sx_factor).min(sw - 1) as usize;
                dst[dst_row + (vx + x) as usize] = src[src_row + src_x];
            }
        }
    } else {
        let x_ratio = if vw > 1 { (sw - 1) as f32 / (vw - 1) as f32 } else { 0.0 };
        let y_ratio = if vh > 1 { (sh - 1) as f32 / (vh - 1) as f32 } else { 0.0 };
        for y in 0..vh {
            let fy = y as f32 * y_ratio;
            let dst_row = ((vy + y) as usize) * dw_usize;
            for x in 0..vw {
                let fx = x as f32 * x_ratio;
                dst[dst_row + (vx + x) as usize] = sample_bilinear(src, sw, sh, fx, fy);
            }
        }
    }
}

pub struct GameWindow {
    window: Arc<Window>,
    surface: softbuffer::Surface<Arc<Window>, Arc<Window>>,
    pub logical_w: u32,
    pub logical_h: u32,
}

impl GameWindow {
    pub fn new(
        event_loop: &ActiveEventLoop,
        logical_w: u32,
        logical_h: u32,
        scale: u32,
        title: &str,
    ) -> Result<Self, String> {
        let scale = scale.max(1);
        let logical_w = logical_w.max(1);
        let logical_h = logical_h.max(1);
        let attrs = Window::default_attributes()
            .with_title(title)
            .with_inner_size(LogicalSize::new(
                (logical_w.saturating_mul(scale)) as f64,
                (logical_h.saturating_mul(scale)) as f64,
            ))
            .with_resizable(true);
        let window = Arc::new(
            event_loop
                .create_window(attrs)
                .map_err(|e| format!("failed to create game window: {e}"))?,
        );
        let context = softbuffer::Context::new(window.clone())
            .map_err(|e| format!("failed to create game softbuffer context: {e}"))?;
        let surface = softbuffer::Surface::new(&context, window.clone())
            .map_err(|e| format!("failed to create game softbuffer surface: {e}"))?;
        Ok(Self {
            window,
            surface,
            logical_w,
            logical_h,
        })
    }

    pub fn window_id(&self) -> WindowId {
        self.window.id()
    }

    pub fn request_redraw(&self) {
        self.window.request_redraw();
    }

    /// Reset OS window inner size to exact 1:1 logical pixels (`Ctrl+0`).
    pub fn reset_to_logical_size(&self, logical_w: u32, logical_h: u32) {
        self.resize_to_scale(logical_w, logical_h, 1);
    }

    /// Resize OS window inner size to an exact integer multiple of logical pixels
    /// (`Ctrl+0` = 1x, `Ctrl+2` = 2x, `Ctrl+3` = 3x).
    pub fn resize_to_scale(&self, logical_w: u32, logical_h: u32, scale: u32) {
        let (w, h) = scaled_logical_size(logical_w, logical_h, scale);
        let _ = self
            .window
            .request_inner_size(LogicalSize::new(w as f64, h as f64));
        self.window.request_redraw();
    }

    /// Map OS window pixel coordinates into logical game coordinates, or `None`
    /// when outside the aspect-locked viewport (inside black bars).
    pub fn cursor_logical(&self, win_x: f64, win_y: f64) -> Option<(i32, i32)> {
        let size = self.window.inner_size();
        window_to_logical(win_x, win_y, size.width, size.height, self.logical_w, self.logical_h)
    }

    pub fn present(&mut self, surf: &GameSurface) -> Result<(), String> {
        let size = self.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return Ok(());
        }
        self.logical_w = surf.w;
        self.logical_h = surf.h;
        let (Some(nw), Some(nh)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return Ok(());
        };
        self.surface
            .resize(nw, nh)
            .map_err(|e| format!("game surface resize failed: {e}"))?;
        let mut buffer = self
            .surface
            .buffer_mut()
            .map_err(|e| format!("game surface buffer_mut failed: {e}"))?;
        blit_scaled(&surf.fb, surf.w, surf.h, &mut buffer, size.width, size.height);
        buffer
            .present()
            .map_err(|e| format!("game surface present failed: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_viewport_modes() {
        // 1:1 exact
        assert_eq!(compute_viewport(640, 480, 640, 480), (0, 0, 640, 480, true));
        // 2x integer nearest
        assert_eq!(compute_viewport(1280, 960, 640, 480), (0, 0, 1280, 960, true));
        // Pillarboxed 1.5x fractional bilinear
        let (vx, vy, vw, vh, near) = compute_viewport(1200, 720, 640, 480);
        assert_eq!(vw, 960);
        assert_eq!(vh, 720);
        assert_eq!(vx, 120);
        assert_eq!(vy, 0);
        assert!(!near);
        // Letterboxed
        let (vx2, vy2, vw2, vh2, _) = compute_viewport(640, 600, 640, 480);
        assert_eq!(vw2, 640);
        assert_eq!(vh2, 480);
        assert_eq!(vx2, 0);
        assert_eq!(vy2, 60);
    }

    #[test]
    fn test_blit_scaled_letterbox_and_nearest() {
        // 2x2 source
        let src = vec![0xFF0000, 0x00FF00, 0x0000FF, 0xFFFFFF];
        // 2x integer scale -> 4x4 dst
        let mut dst = vec![0x123456; 16];
        blit_scaled(&src, 2, 2, &mut dst, 4, 4);
        assert_eq!(dst[0], 0xFF0000);
        assert_eq!(dst[1], 0xFF0000);
        assert_eq!(dst[2], 0x00FF00);
        assert_eq!(dst[15], 0xFFFFFF);

        // Letterbox bars are black (0x000000)
        let mut dst_lb = vec![0xABCDEF; 4 * 6];
        blit_scaled(&src, 2, 2, &mut dst_lb, 4, 6);
        assert_eq!(dst_lb[0], 0x000000); // top black bar
        assert_eq!(dst_lb[5 * 4], 0x000000); // bottom black bar
        assert_eq!(dst_lb[1 * 4], 0xFF0000); // active region starts at y=1
    }

    #[test]
    fn test_blit_scaled_bilinear() {
        let src = vec![0x000000, 0xFFFFFF, 0x000000, 0xFFFFFF];
        let mut dst = vec![0; 3 * 3];
        blit_scaled(&src, 2, 2, &mut dst, 3, 3);
        // Middle pixel should be ~mid gray
        let mid = dst[1 * 3 + 1];
        let r = (mid >> 16) & 0xFF;
        assert!(r >= 120 && r <= 136, "expected mid gray, got r={r}");
    }

    #[test]
    fn test_window_to_logical() {
        // 1:1 exact
        assert_eq!(window_to_logical(0.0, 0.0, 640, 480, 640, 480), Some((0, 0)));
        assert_eq!(window_to_logical(639.9, 479.9, 640, 480, 640, 480), Some((639, 479)));
        assert_eq!(window_to_logical(640.0, 100.0, 640, 480, 640, 480), None);
        assert_eq!(window_to_logical(-1.0, 10.0, 640, 480, 640, 480), None);

        // 2x integer scale
        assert_eq!(window_to_logical(20.0, 40.0, 1280, 960, 640, 480), Some((10, 20)));
        assert_eq!(window_to_logical(1279.0, 959.0, 1280, 960, 640, 480), Some((639, 479)));

        // Pillarbox: 1200x720 -> viewport x=120..1080, y=0..720 (vw=960, vh=720)
        assert_eq!(window_to_logical(119.9, 360.0, 1200, 720, 640, 480), None); // left bar
        assert_eq!(window_to_logical(1080.0, 360.0, 1200, 720, 640, 480), None); // right bar
        assert_eq!(window_to_logical(120.0, 0.0, 1200, 720, 640, 480), Some((0, 0)));
        assert_eq!(window_to_logical(600.0, 360.0, 1200, 720, 640, 480), Some((320, 240)));

        // Letterbox: 640x600 -> viewport x=0..640, y=60..540 (vw=640, vh=480)
        assert_eq!(window_to_logical(320.0, 59.9, 640, 600, 640, 480), None); // top bar
        assert_eq!(window_to_logical(320.0, 540.0, 640, 600, 640, 480), None); // bottom bar
        assert_eq!(window_to_logical(10.0, 60.0, 640, 600, 640, 480), Some((10, 0)));
        assert_eq!(window_to_logical(639.0, 539.0, 640, 600, 640, 480), Some((639, 479)));

        // Zero sizes and non-finite coords
        assert_eq!(window_to_logical(0.0, 0.0, 0, 480, 640, 480), None);
        assert_eq!(window_to_logical(0.0, 0.0, 640, 480, 0, 480), None);
        assert_eq!(window_to_logical(f64::NAN, 10.0, 640, 480, 640, 480), None);
        assert_eq!(window_to_logical(10.0, f64::INFINITY, 640, 480, 640, 480), None);
    }

    #[test]
    fn test_compute_viewport_symmetry() {
        // Ultrawide pillarbox
        let (vx, vy, vw, vh, _) = compute_viewport(2000, 480, 640, 480);
        assert_eq!(vy, 0);
        assert_eq!(vh, 480);
        assert_eq!(vw, 640);
        assert_eq!(vx, 2000 - (vx + vw));

        // Ultratall letterbox
        let (vx2, vy2, vw2, vh2, _) = compute_viewport(640, 1480, 640, 480);
        assert_eq!(vx2, 0);
        assert_eq!(vw2, 640);
        assert_eq!(vh2, 480);
        assert_eq!(vy2, 1480 - (vy2 + vh2));
    }

    #[test]
    fn test_scaled_logical_size_integer_hotkeys() {
        // Ctrl+0 -> 1x, Ctrl+2 -> 2x, Ctrl+3 -> 3x
        assert_eq!(scaled_logical_size(640, 480, 1), (640, 480));
        assert_eq!(scaled_logical_size(640, 480, 2), (1280, 960));
        assert_eq!(scaled_logical_size(640, 480, 3), (1920, 1440));
        // Zero clamping safety
        assert_eq!(scaled_logical_size(640, 480, 0), (640, 480));
        assert_eq!(scaled_logical_size(0, 0, 2), (2, 2));
        // Exact integer viewport match with zero black bars & nearest-neighbour
        for s in [1u32, 2, 3] {
            let (w, h) = scaled_logical_size(640, 480, s);
            assert_eq!(compute_viewport(w, h, 640, 480), (0, 0, w, h, true));
        }
    }
}
