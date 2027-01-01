//! `pyro.game` — Tilemap renderer with camera offset and viewport culling (G3).

use std::sync::Arc;

use crate::game::sprite::{blit_region, Sprite, SpriteOpts};
use crate::game::GameSurface;

#[derive(Clone, Debug)]
pub struct Tilemap {
    pub tileset: Arc<Sprite>,
    pub tile_w: u32,
    pub tile_h: u32,
    pub cols: u32,
    pub rows: u32,
}

impl Tilemap {
    /// Validate non-zero `tile_w`/`tile_h`/`cols`/`rows` and that `tileset`
    /// holds at least one full tile.
    pub fn new(
        tileset: Arc<Sprite>,
        tile_w: u32,
        tile_h: u32,
        cols: u32,
        rows: u32,
    ) -> Result<Self, String> {
        if tile_w == 0 || tile_h == 0 {
            return Err("tilemap tile_w and tile_h must be > 0".to_string());
        }
        if cols == 0 || rows == 0 {
            return Err("tilemap cols and rows must be > 0".to_string());
        }
        if tileset.w < tile_w || tileset.h < tile_h {
            return Err(format!(
                "tileset ({}x{}) is smaller than tile size ({tile_w}x{tile_h})",
                tileset.w, tileset.h
            ));
        }
        Ok(Self {
            tileset,
            tile_w,
            tile_h,
            cols,
            rows,
        })
    }

    /// Number of tiles per row in the tileset sheet.
    #[inline]
    pub fn tileset_cols(&self) -> u32 {
        self.tileset.w / self.tile_w
    }

    /// Total number of valid 1-based tiles in the tileset sheet.
    #[inline]
    pub fn tile_count(&self) -> u32 {
        (self.tileset.w / self.tile_w).saturating_mul(self.tileset.h / self.tile_h)
    }

    /// Draw flat `map` (row-major, length >= `cols * rows`; extra entries are
    /// ignored, shorter slices are safely bounded). Tile value `0` is empty and
    /// skipped. 1-based indices slice `tileset` row-major. Applies pixel camera
    /// offset `(cam_x, cam_y)` and culls off-screen tiles.
    pub fn draw_tiles(&self, surf: &mut GameSurface, map: &[u32], cam_x: i32, cam_y: i32) {
        self.draw_tiles_with_alpha(surf, map, cam_x, cam_y, 1.0);
    }

    /// Same as [`Self::draw_tiles`], with an explicit alpha multiplier (`0.0..=1.0`).
    pub fn draw_tiles_with_alpha(
        &self,
        surf: &mut GameSurface,
        map: &[u32],
        cam_x: i32,
        cam_y: i32,
        alpha: f32,
    ) {
        let ts_cols = self.tileset_cols();
        let count = self.tile_count();
        if ts_cols == 0 || count == 0 || surf.w == 0 || surf.h == 0 || map.is_empty() {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }

        let tw = self.tile_w as i64;
        let th = self.tile_h as i64;
        let sw = surf.w as i64;
        let sh = surf.h as i64;
        let cx = cam_x as i64;
        let cy = cam_y as i64;

        // Narrow row/column loops strictly to tiles intersecting [0..sw, 0..sh].
        let c_start = cx.div_euclid(tw).max(0).min(self.cols as i64) as u32;
        let c_end = cx
            .saturating_add(sw)
            .saturating_add(tw - 1)
            .div_euclid(tw)
            .max(0)
            .min(self.cols as i64) as u32;
        let r_start = cy.div_euclid(th).max(0).min(self.rows as i64) as u32;
        let r_end = cy
            .saturating_add(sh)
            .saturating_add(th - 1)
            .div_euclid(th)
            .max(0)
            .min(self.rows as i64) as u32;

        if c_start >= c_end || r_start >= r_end {
            return;
        }

        let opts = SpriteOpts {
            alpha: a,
            ..SpriteOpts::default()
        };
        let map_cols = self.cols as usize;

        for r in r_start..r_end {
            let row_off = (r as usize).saturating_mul(map_cols);
            if row_off >= map.len() {
                break;
            }
            let dy = ((r as i64).saturating_mul(th).saturating_sub(cy)) as i32;
            for c in c_start..c_end {
                let idx_pos = row_off.saturating_add(c as usize);
                if idx_pos >= map.len() {
                    break;
                }
                let tile_id = map[idx_pos];
                if tile_id == 0 || tile_id > count {
                    continue;
                }
                let zero_idx = tile_id - 1;
                let src_col = zero_idx % ts_cols;
                let src_row = zero_idx / ts_cols;
                let src_x = src_col.saturating_mul(self.tile_w);
                let src_y = src_row.saturating_mul(self.tile_h);
                let dx = ((c as i64).saturating_mul(tw).saturating_sub(cx)) as i32;
                blit_region(
                    surf,
                    &self.tileset,
                    src_x,
                    src_y,
                    self.tile_w,
                    self.tile_h,
                    dx,
                    dy,
                    opts,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::pack_rgb;

    /// Build a 4x4 tileset (2x2 grid of 2x2 px tiles) with 4 distinct opaque colors:
    /// tile 1 (top-left): red, tile 2 (top-right): green,
    /// tile 3 (bottom-left): blue, tile 4 (bottom-right): yellow.
    fn make_2x2_tileset() -> Arc<Sprite> {
        let r = 0xFFFF_0000_u32;
        let g = 0xFF00_FF00_u32;
        let b = 0xFF00_00FF_u32;
        let y = 0xFFFF_FF00_u32;
        let px = vec![
            r, r, g, g,
            r, r, g, g,
            b, b, y, y,
            b, b, y, y,
        ];
        Arc::new(Sprite { w: 4, h: 4, data: crate::game::sprite::SpriteData::Rgba(px) })
    }

    #[test]
    fn test_tilemap_validation() {
        let ts = make_2x2_tileset();
        assert!(Tilemap::new(ts.clone(), 0, 2, 3, 2).is_err());
        assert!(Tilemap::new(ts.clone(), 2, 0, 3, 2).is_err());
        assert!(Tilemap::new(ts.clone(), 2, 2, 0, 2).is_err());
        assert!(Tilemap::new(ts.clone(), 2, 2, 3, 0).is_err());
        assert!(Tilemap::new(ts.clone(), 8, 2, 3, 2).is_err());
        let tm = Tilemap::new(ts, 2, 2, 3, 2).unwrap();
        assert_eq!(tm.tileset_cols(), 2);
        assert_eq!(tm.tile_count(), 4);
    }

    #[test]
    fn test_tilemap_draw_and_empty_skip() {
        let tm = Tilemap::new(make_2x2_tileset(), 2, 2, 3, 2).unwrap();
        let mut s = GameSurface::new(6, 4);
        s.clear([0, 0, 0, 255]);
        // Row 0: [red, empty, green]
        // Row 1: [blue, yellow, out-of-range(99)]
        let map = [1, 0, 2, 3, 4, 99];
        tm.draw_tiles(&mut s, &map, 0, 0);

        assert_eq!(s.fb[0 * 6 + 0], pack_rgb(255, 0, 0));
        assert_eq!(s.fb[1 * 6 + 1], pack_rgb(255, 0, 0));
        assert_eq!(s.fb[0 * 6 + 2], 0); // skipped tile 0
        assert_eq!(s.fb[1 * 6 + 3], 0);
        assert_eq!(s.fb[0 * 6 + 4], pack_rgb(0, 255, 0));
        assert_eq!(s.fb[2 * 6 + 0], pack_rgb(0, 0, 255));
        assert_eq!(s.fb[2 * 6 + 2], pack_rgb(255, 255, 0));
        assert_eq!(s.fb[2 * 6 + 4], 0); // skipped out-of-range 99
    }

    #[test]
    fn test_tilemap_camera_offset_and_culling() {
        let tm = Tilemap::new(make_2x2_tileset(), 2, 2, 3, 2).unwrap();
        let mut s = GameSurface::new(4, 4);
        s.clear([0, 0, 0, 255]);
        let map = [1, 2, 3, 4, 1, 2];

        // Shift right by 2 px and down by 1 px:
        // col 0 is culled completely; col 1 (tile 2 = green) appears at x=0..2, y=-1..1.
        tm.draw_tiles(&mut s, &map, 2, 1);
        assert_eq!(s.fb[0 * 4 + 0], pack_rgb(0, 255, 0)); // tile 2 bottom row at y=0
        assert_eq!(s.fb[0 * 4 + 2], pack_rgb(0, 0, 255)); // tile 3 bottom row at y=0
        assert_eq!(s.fb[1 * 4 + 0], pack_rgb(255, 0, 0)); // tile 1 (row 1, col 1) at y=1..3
        assert_eq!(s.fb[1 * 4 + 2], pack_rgb(0, 255, 0)); // tile 2 (row 1, col 2) at y=1..3
        assert_eq!(s.fb[3 * 4 + 0], 0); // below map

        // Camera far off-screen: draws nothing, no panic.
        s.clear([0, 0, 0, 255]);
        tm.draw_tiles(&mut s, &map, 100, 100);
        assert!(s.fb.iter().all(|&px| px == 0));
        tm.draw_tiles(&mut s, &map, -100, -100);
        assert!(s.fb.iter().all(|&px| px == 0));
    }
}
