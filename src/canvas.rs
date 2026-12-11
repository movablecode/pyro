use cosmic_text::{Buffer, Color, FontSystem, SwashCache, SwashContent};

#[derive(Clone, Copy)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: [f32; 4],
}

#[derive(Clone, Copy)]
pub struct ClipBounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Destination surface of one paint/blit call (h-02c3a): the full pixel
/// buffer size plus the clip rect the call must never draw outside.
#[derive(Clone, Copy)]
pub struct PaintSurface {
    pub width: u32,
    pub height: u32,
    pub clip: ClipBounds,
}

/// Where a text buffer lands on a [`PaintSurface`]: text-block origin,
/// DPI scale, and the color glyphs fall back to when they carry none.
#[derive(Clone, Copy)]
pub struct TextPlacement {
    pub left: f32,
    pub top: f32,
    pub scale: f32,
    pub default_color: Color,
}

#[inline]
pub fn linear_to_srgb_u8(c: f32) -> u8 {
    let clamped = c.clamp(0.0, 1.0);
    let srgb = if clamped <= 0.0031308 {
        clamped * 12.92
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    };
    (srgb * 255.0).round() as u8
}

#[inline]
pub fn rgba_to_u32(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[inline]
pub(crate) fn blend_pixel(dst: u32, sr: u8, sg: u8, sb: u8, sa: u8) -> u32 {
    if sa == 0 {
        return dst;
    }
    if sa == 255 {
        return rgba_to_u32(sr, sg, sb);
    }
    let a = sa as u32;
    let inv = 255 - a;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let rr = (sr as u32 * a + dr * inv) / 255;
    let rg = (sg as u32 * a + dg * inv) / 255;
    let rb = (sb as u32 * a + db * inv) / 255;
    (rr << 16) | (rg << 8) | rb
}

pub fn fill_rect(pixels: &mut [u32], buf_w: u32, buf_h: u32, r: &Rect) {
    let x0 = (r.x.floor() as i32).max(0);
    let y0 = (r.y.floor() as i32).max(0);
    let x1 = ((r.x + r.w).ceil() as i32).min(buf_w as i32);
    let y1 = ((r.y + r.h).ceil() as i32).min(buf_h as i32);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let sr = linear_to_srgb_u8(r.color[0]);
    let sg = linear_to_srgb_u8(r.color[1]);
    let sb = linear_to_srgb_u8(r.color[2]);
    let sa = (r.color[3].clamp(0.0, 1.0) * 255.0).round() as u8;

    let stride = buf_w as usize;
    if sa == 255 {
        let solid = rgba_to_u32(sr, sg, sb);
        for py in y0..y1 {
            let row_start = py as usize * stride + x0 as usize;
            let row_end = py as usize * stride + x1 as usize;
            pixels[row_start..row_end].fill(solid);
        }
    } else if sa > 0 {
        for py in y0..y1 {
            let row = py as usize * stride;
            for px in x0..x1 {
                let idx = row + px as usize;
                pixels[idx] = blend_pixel(pixels[idx], sr, sg, sb, sa);
            }
        }
    }
}

pub fn draw_text_buffer(
    pixels: &mut [u32],
    surface: &PaintSurface,
    place: &TextPlacement,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    text_buf: &Buffer,
) {
    // h-02c3a: surface/placement params structs; the paint body below is
    // byte-identical to the old positional wall.
    let buf_w = surface.width;
    let buf_h = surface.height;
    let clip = surface.clip;
    let TextPlacement { left, top, scale, default_color } = *place;
    let min_x = clip.left.max(0);
    let min_y = clip.top.max(0);
    let max_x = clip.right.min(buf_w as i32);
    let max_y = clip.bottom.min(buf_h as i32);
    if min_x >= max_x || min_y >= max_y {
        return;
    }

    let stride = buf_w as usize;
    for run in text_buf.layout_runs() {
        let run_top = (top + run.line_top * scale).floor() as i32 - 4;
        let run_bottom = (top + (run.line_top + run.line_height) * scale).ceil() as i32 + 4;
        if run_bottom < min_y {
            continue;
        }
        if run_top >= max_y {
            break;
        }
        for glyph in run.glyphs.iter() {
            let physical = glyph.physical((left, top), scale);
            let Some(image) = swash_cache.get_image(font_system, physical.cache_key) else {
                continue;
            };
            let gw = image.placement.width as i32;
            let gh = image.placement.height as i32;
            if gw <= 0 || gh <= 0 {
                continue;
            }
            let gx0 = physical.x + image.placement.left;
            let gy0 = physical.y + (run.line_y * scale).round() as i32 - image.placement.top;

            let glyph_color = glyph.color_opt.unwrap_or(default_color);
            let cr = glyph_color.r();
            let cg = glyph_color.g();
            let cb = glyph_color.b();

            match image.content {
                SwashContent::Mask => {
                    for iy in 0..gh {
                        let py = gy0 + iy;
                        if py < min_y || py >= max_y {
                            continue;
                        }
                        let row = py as usize * stride;
                        let src_row = (iy * gw) as usize;
                        for ix in 0..gw {
                            let px = gx0 + ix;
                            if px < min_x || px >= max_x {
                                continue;
                            }
                            let alpha = image.data[src_row + ix as usize];
                            if alpha > 0 {
                                let idx = row + px as usize;
                                pixels[idx] = blend_pixel(pixels[idx], cr, cg, cb, alpha);
                            }
                        }
                    }
                }
                SwashContent::SubpixelMask => {
                    for iy in 0..gh {
                        let py = gy0 + iy;
                        if py < min_y || py >= max_y {
                            continue;
                        }
                        let row = py as usize * stride;
                        let src_row = (iy * gw * 4) as usize;
                        for ix in 0..gw {
                            let px = gx0 + ix;
                            if px < min_x || px >= max_x {
                                continue;
                            }
                            let si = src_row + (ix as usize) * 4;
                            let ar = image.data[si];
                            let ag = image.data[si + 1];
                            let ab = image.data[si + 2];
                            let alpha = ((ar as u16 + ag as u16 + ab as u16) / 3) as u8;
                            if alpha > 0 {
                                let idx = row + px as usize;
                                pixels[idx] = blend_pixel(pixels[idx], cr, cg, cb, alpha);
                            }
                        }
                    }
                }
                SwashContent::Color => {
                    for iy in 0..gh {
                        let py = gy0 + iy;
                        if py < min_y || py >= max_y {
                            continue;
                        }
                        let row = py as usize * stride;
                        let src_row = (iy * gw * 4) as usize;
                        for ix in 0..gw {
                            let px = gx0 + ix;
                            if px < min_x || px >= max_x {
                                continue;
                            }
                            let si = src_row + (ix as usize) * 4;
                            let r = image.data[si];
                            let g = image.data[si + 1];
                            let b = image.data[si + 2];
                            let a = image.data[si + 3];
                            if a > 0 {
                                let idx = row + px as usize;
                                pixels[idx] = blend_pixel(pixels[idx], r, g, b, a);
                            }
                        }
                    }
                }
            }
        }
    }
}
