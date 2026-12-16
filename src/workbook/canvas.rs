//! Typed, blank canvas. Every mark is supplied by this turn's model tools.
//! Coordinates, colors and bitmap bounds are checked on both sides of FFI.
use crate::{grid::Grid, tools::R};
use std::collections::BTreeMap;
extern "C" {
    fn pilot_raster(
        dest: *mut u8,
        len: usize,
        w: i32,
        h: i32,
        ink: u8,
        kind: i32,
        points: *const i32,
        count: i32,
        stroke: i32,
    ) -> i32;
}
#[derive(Clone)]
pub struct Canvas {
    w: usize,
    h: usize,
    rgb: Vec<String>,
    pixels: Vec<u8>,
}
impl Canvas {
    pub fn new(w: usize, h: usize) -> R<Self> {
        if !(8..=256).contains(&w) || !(8..=192).contains(&h) {
            return Err("Bad canvas size".into());
        }
        Ok(Self {
            w,
            h,
            rgb: vec!["FFFFFF".into()],
            pixels: vec![0; w * h],
        })
    }
    pub fn paint(&mut self, tool: &str, ink: &str, coords: &[i32]) -> R<bool> {
        let color = ink.strip_prefix('#').unwrap_or(ink).to_ascii_uppercase();
        if !matches!(color.len(), 3 | 6) || !color.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid paint color".into());
        }
        let color = if color.len() == 3 {
            color.chars().flat_map(|c| [c, c]).collect()
        } else {
            color
        };
        let (kind, size) = match tool {
            "r" | "rectangles" => (5, 1),
            "o" | "ovals" => (6, 1),
            "d" | "dots" | "dot" => (7, 1),
            "rectangle" | "rect" => (1, 1),
            "oval" | "ellipse" => (2, 1),
            "l" | "line" | "path" => (3, 1),
            "b" | "brush" => (3, 2),
            "p" | "polygon" | "poly" => (4, 1),
            _ => return Err("Unknown brush".into()),
        };
        let min = if kind == 7 { 2 } else { 4 };
        if !(min..=128).contains(&coords.len())
            || coords.len() % 2 != 0
            || !coords.iter().all(|p| (-512..=512).contains(p))
        {
            return Err("Invalid coordinates".into());
        }
        let i = self
            .rgb
            .iter()
            .position(|s| s == &color)
            .unwrap_or(self.rgb.len());
        // The raster, indexed PNG and workbook all support 256 colors.
        // At capacity, paint a mask first. A slot is reusable when this
        // exact stroke will cover every visible use of its previous ink.
        let mask = i > u8::MAX as usize;
        let mut target = if mask {
            vec![0; self.pixels.len()]
        } else {
            self.pixels.clone()
        };
        // SAFETY: both slices live for this call, lengths checked above
        // and in C. No retained pointers, callbacks or shared writes.
        let ok = unsafe {
            pilot_raster(
                target.as_mut_ptr(),
                target.len(),
                self.w as i32,
                self.h as i32,
                if mask { 1 } else { i as u8 },
                kind,
                coords.as_ptr(),
                coords.len() as i32,
                size,
            )
        };
        if ok != 1 {
            return Err("Invalid brush geometry".into());
        }
        if mask {
            if !target.contains(&1) {
                return Ok(false);
            }
            let mut kept = [false; 256];
            for (&slot, &covered) in self.pixels.iter().zip(&target) {
                if covered == 0 {
                    kept[slot as usize] = true
                }
            }
            let next = kept
                .iter()
                .position(|&in_use| !in_use)
                .ok_or("The drawing reached 256 visible colors.")?;
            self.rgb[next] = color;
            for (slot, covered) in self.pixels.iter_mut().zip(target) {
                if covered != 0 {
                    *slot = next as u8
                }
            }
            return Ok(true);
        }
        let changed = self.pixels != target;
        if changed {
            self.pixels = target;
            if i == self.rgb.len() {
                self.rgb.push(color)
            }
        }
        Ok(changed)
    }
    /// Compare what the user can see, ignoring palette order and unused slots.
    pub fn renders_same(&self, other: &Self) -> bool {
        self.w == other.w
            && self.h == other.h
            && self
                .pixels
                .iter()
                .zip(&other.pixels)
                .all(|(&a, &b)| self.rgb[a as usize] == other.rgb[b as usize])
    }
    pub fn grid(&self) -> Grid {
        let mut colors = BTreeMap::new();
        let mut counts = [0usize; 256];
        for &k in &self.pixels {
            counts[k as usize] += 1
        }
        for (i, rgb) in self.rgb.iter().enumerate() {
            if counts[i] > 0 {
                colors.insert(i as u8, rgb.clone());
            }
        }
        let background = *colors
            .keys()
            .max_by_key(|i| counts[**i as usize])
            .unwrap_or(&0);
        Grid {
            pixels: self
                .pixels
                .chunks_exact(self.w)
                .map(|p| p.to_vec())
                .collect(),
            colors,
            background,
            width: self.w,
            height: self.h,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_palette_round_trips_and_edits_reuse_only_covered_ink() {
        let mut page = Canvas::new(16, 16).unwrap();
        for i in 0..256 {
            let x = i % 16;
            let y = i / 16;
            assert!(page
                .paint("rectangle", &format!("{i:06X}"), &[x, y, x, y])
                .unwrap());
        }
        let g = page.grid();
        assert_eq!(g.colors.len(), 256);
        let d = super::super::Draft::from_grid(g.clone()).unwrap();
        assert_eq!(super::super::verify(&d.bytes, &g).unwrap(), 256);
        assert!(page.paint("rectangle", "F0CCEA", &[0, 0, 0, 0]).unwrap());
        let new = page.grid();
        assert_eq!(new.colors[&new.pixels[0][0]], "F0CCEA");
        for i in 1..256 {
            assert_eq!(new.colors[&new.pixels[i / 16][i % 16]], format!("{i:06X}"))
        }
    }
    #[test]
    fn palette_overflow_preserves_every_cell() {
        let mut page = Canvas::new(32, 16).unwrap();
        for i in 0..256 {
            let x = i % 16 * 2;
            let y = i / 16;
            assert!(page
                .paint("rectangle", &format!("{i:06X}"), &[x, y, x + 1, y])
                .unwrap());
        }
        let original = page.grid();
        assert!(page.paint("rectangle", "F0CCEA", &[0, 0, 0, 0]).is_err());
        let after = page.grid();
        assert_eq!(after.colors, original.colors);
        assert_eq!(after.pixels, original.pixels);
        assert!(page.paint("rectangle", "000001", &[0, 0, 1, 0]).unwrap());
        assert!(page.paint("rectangle", "F0CCEA", &[0, 0, 0, 0]).unwrap());
        let new = page.grid();
        assert_eq!(new.colors[&new.pixels[0][0]], "F0CCEA");
        assert_eq!(new.colors[&new.pixels[0][1]], "000001")
    }
    #[test]
    fn batched_shapes_are_equivalent_and_disjoint() {
        let mut fast = Canvas::new(64, 32).unwrap();
        let mut old = fast.clone();
        for (group, single, xy) in [
            ("r", "rectangle", [1, 0, 4, 6, 24, 20, 21, 11]),
            ("o", "oval", [8, 14, 7, 5, 38, 18, 3, 9]),
        ] {
            assert!(fast.paint(group, "#ace", &xy).unwrap());
            for coords in xy.chunks_exact(4) {
                assert!(old.paint(single, "AACCEE", coords).unwrap());
            }
        }
        fast.paint("d", "000", &[9, 14, 23, 21, 48, 31]).unwrap();
        for (x, y) in [(9, 14), (23, 21), (48, 31)] {
            old.paint("rect", "000000", &[x, y, x, y]).unwrap();
        }
        assert!(fast.renders_same(&old));
        for (tool, coords) in [
            ("r", &[2, 0, 1, 1, 2, 3][..]),
            ("o", &[4, 4, 1, 1, 4, 5, 0, 3]),
            ("d", &[7]),
            ("d", &[4, 5, 513, 3]),
            ("oval", &[1, 1, 1, 1, 2, 2, 2, 2]),
            ("l", &[3, 3]),
        ] {
            assert!(fast.paint(tool, "FED", coords).is_err());
            assert!(fast.renders_same(&old));
        }
        assert!(fast.paint("d", "7db", &[0, 0]).unwrap());
        assert!(!fast.renders_same(&old));
        assert!(fast.paint("d", "FFF", &[0, 0]).unwrap());
        assert!(fast.renders_same(&old));
        assert!(!fast.renders_same(&Canvas::new(32, 64).unwrap()));
    }
    #[test]
    fn clipping_validation_and_no_effect() {
        let mut a = Canvas::new(32, 32).unwrap();
        assert!(a.paint("rectangle", "12AB45", &[-40, -40, 0, 0]).unwrap());
        assert!(!a.paint("rectangle", "12AB45", &[-5, -4, 0, 0]).unwrap());
        assert!(a.paint("oval", "CDEF01", &[31, 24, 8, 6]).unwrap());
        assert!(a
            .paint("poly", "000000", &[3, 0, 3, 6, 14, 10, 31, 31])
            .unwrap());
        assert!(a.paint("brush", "111111", &[0, 31, 32, -2]).unwrap());
        assert!(a.paint("line", "1234", &[1, 1, 2, 2]).is_err());
        assert!(a.paint("bad", "123456", &[1, 1, 2, 2]).is_err());
        for pts in [&[0, 4, 9][..], &[0, 4, 10000, 8], &[-700, 0, 22, 19]] {
            assert!(a.paint("line", "FFBB11", pts).is_err());
        }
        let g = a.grid();
        assert_eq!(g.colors.len(), 5);
        assert_eq!(g.pixels[0][0], 1)
    }
}
