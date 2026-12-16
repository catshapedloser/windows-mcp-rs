//! Convert an indexed picture into nonoverlapping Excel areas. Keep the Name Box
//! below its length limit, group identical rows, and verify every rendered pixel.
use crate::tools::R;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone)]
pub struct Grid {
    pub pixels: Vec<Vec<u8>>,
    pub colors: BTreeMap<u8, String>,
    pub background: u8,
    pub width: usize,
    pub height: usize,
}

pub fn address(x: usize, y: usize) -> String {
    let letter = |x: usize| (b'A' + x as u8) as char;
    if x < 26 {
        format!("{}{}", letter(x), y + 1)
    } else {
        format!("{}{}{}", letter(x / 26 - 1), letter(x % 26), y + 1)
    }
}
fn area(x: usize, y: usize, r: usize, b: usize) -> String {
    if x == r && y == b {
        address(x, y)
    } else {
        format!("{}:{}", address(x, y), address(r, b))
    }
}
impl Grid {
    pub fn parse(v: &serde_json::Value) -> R<Self> {
        let rows = v["rows"].as_array().ok_or("grid requires rows")?;
        if !(2..=32).contains(&rows.len()) {
            return Err("expected 2..32 rows".into());
        }
        let width = rows[0].as_str().ok_or("invalid first row")?.len();
        if !(2..=32).contains(&width) {
            return Err("expected 2..32 columns".into());
        }
        let mut pixels = vec![];
        let mut colors = BTreeMap::new();
        let mut counts = BTreeMap::<u8, usize>::new();
        for row in rows {
            let s = row.as_str().ok_or("expected string rows")?;
            if s.len() != width || !s.is_ascii() {
                return Err("use equal width ASCII rows".into());
            }
            for c in s.bytes() {
                let color = v["palette"][(c as char).to_string()]
                    .as_str()
                    .ok_or("missing color")?;
                if color.len() != 6 || !color.bytes().all(|v| v.is_ascii_hexdigit()) {
                    return Err("expected a six digit RGB value".into());
                }
                colors.insert(c, color.to_ascii_uppercase());
                *counts.entry(c).or_default() += 1;
            }
            pixels.push(s.as_bytes().to_vec());
        }
        if !(2..=16).contains(&colors.len())
            || colors.values().collect::<BTreeSet<_>>().len() != colors.len()
        {
            return Err("expected 2..16 distinct swatches".into());
        }
        let background = counts.into_iter().max_by_key(|(_, n)| *n).unwrap().0;
        Ok(Self {
            pixels,
            colors,
            background,
            width,
            height: rows.len(),
        })
    }
    pub fn full_range(&self) -> String {
        area(0, 0, self.width - 1, self.height - 1)
    }
    pub fn areas(&self, c: u8) -> Vec<String> {
        if c == self.background {
            return vec![self.full_range()];
        }
        let mut seen = vec![vec![false; self.width]; self.height];
        let mut result = Vec::new();
        let mut current = String::new();
        for y in 0..self.height {
            for x in 0..self.width {
                if seen[y][x] || self.pixels[y][x] != c {
                    continue;
                }
                let mut r = x;
                while r + 1 < self.width && !seen[y][r + 1] && self.pixels[y][r + 1] == c {
                    r += 1;
                }
                let mut b = y;
                while b + 1 < self.height
                    && (x..=r).all(|i| !seen[b + 1][i] && self.pixels[b + 1][i] == c)
                {
                    b += 1;
                }
                for row in &mut seen[y..=b] {
                    row[x..=r].fill(true);
                }
                let a = area(x, y, r, b);
                if current.len() + a.len() + 1 > 240 {
                    result.push(std::mem::take(&mut current));
                }
                if !current.is_empty() {
                    current.push(',');
                }
                current.push_str(&a);
            }
        }
        if !current.is_empty() {
            result.push(current);
        }
        result
    }
    /// Coalesce only changed cells. Palette indices are local to a frame,
    /// so compare the colors, not the indices. One changed block can be a
    /// single native range regardless of its area.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn changes_since(&self, previous: &Self) -> R<Vec<(i32, String)>> {
        if self.width != previous.width
            || self.height != previous.height
            || self.width == 0
            || self.height == 0
            || self.width > 256
            || self.height > 192
        {
            return Err("The grid changed dimensions.".into());
        }
        let flat = |g: &Grid| -> R<Vec<i32>> {
            if g.pixels.len() != g.height || g.pixels.iter().any(|r| r.len() != g.width) {
                return Err("Invalid grid bounds".into());
            }
            let mut palette = [-1; 256];
            for (&index, color) in &g.colors {
                if color.len() != 6 || !color.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err("Invalid palette.".into());
                }
                palette[index as usize] =
                    i32::from_str_radix(color, 16).map_err(|_| "Invalid color.")?;
            }
            let v = g
                .pixels
                .iter()
                .flatten()
                .map(|&c| palette[c as usize])
                .collect::<Vec<_>>();
            if v.contains(&-1) {
                return Err("A color is missing.".into());
            }
            Ok(v)
        };
        let mut dirty = flat(self)?;
        for (n, p) in dirty.iter_mut().zip(flat(previous)?) {
            if *n == p {
                *n = -1
            }
        }
        let mut pending = BTreeMap::<i32, String>::new();
        let mut groups = Vec::new();
        let w = self.width;
        for y in 0..self.height {
            for x in 0..w {
                let rgb = dirty[y * w + x];
                if rgb < 0 {
                    continue;
                }
                let mut r = x;
                while r + 1 < w && dirty[y * w + r + 1] == rgb {
                    r += 1
                }
                let mut b = y;
                while b + 1 < self.height
                    && dirty[(b + 1) * w + x..=(b + 1) * w + r]
                        .iter()
                        .all(|v| *v == rgb)
                {
                    b += 1
                }
                for j in y..=b {
                    dirty[j * w + x..=j * w + r].fill(-1)
                }
                let span = area(x, y, r, b);
                let batch = pending.entry(rgb).or_default();
                if batch.len() + span.len() + 1 > 238 {
                    groups.push((rgb, std::mem::take(batch)))
                }
                if !batch.is_empty() {
                    batch.push(',')
                }
                batch.push_str(&span);
            }
        }
        groups.extend(pending);
        Ok(groups)
    }
    pub fn verify(
        &self,
        mut pixel: impl FnMut(usize, usize) -> [u8; 3],
    ) -> R<BTreeMap<u8, [u8; 3]>> {
        let mut samples = BTreeMap::<u8, BTreeMap<[u8; 3], usize>>::new();
        for (y, row) in self.pixels.iter().enumerate() {
            for (x, c) in row.iter().enumerate() {
                *samples
                    .entry(*c)
                    .or_default()
                    .entry(pixel(x, y))
                    .or_default() += 1;
            }
        }
        let mut actual = BTreeMap::new();
        let mut bad = 0;
        for (c, counts) in samples {
            let (&color, _) = counts.iter().max_by_key(|(_, n)| *n).unwrap();
            let want = u32::from_str_radix(&self.colors[&c], 16)
                .unwrap()
                .to_be_bytes();
            for (seen, n) in counts {
                if seen
                    .into_iter()
                    .zip(&want[1..])
                    .any(|(a, b)| a.abs_diff(*b) > 6)
                {
                    bad += n;
                }
            }
            actual.insert(c, color);
        }
        let distinct = actual.values().collect::<BTreeSet<_>>().len();
        if bad > 0 || distinct != self.colors.len() {
            return Err(format!(
                "[FAILED: no_effect] {bad} nonmatching cells, {distinct}/{} distinct colors",
                self.colors.len()
            ));
        }
        Ok(actual)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changes_do_not_repaint_existing_cells() {
        let grids = |w: usize, h: usize, color: u8| Grid {
            width: w,
            height: h,
            background: color,
            pixels: vec![vec![color; w]; h],
            colors: BTreeMap::from([
                (1, "FEFEFE".to_owned()),
                (2, "FF1493".to_owned()),
                (3, "FEFEFE".to_owned()),
            ]),
        };
        let old = grids(150, 104, 1);
        let mut new = grids(150, 104, 3);
        assert!(new.changes_since(&old).unwrap().is_empty());
        for row in &mut new.pixels[6..=44] {
            row[26..=34].fill(2)
        }
        new.pixels[103][149] = 2;
        assert_eq!(
            new.changes_since(&old).unwrap(),
            vec![(0xff1493, "AA7:AI45,ET104".to_owned())]
        );
        let alternate = grids(1, 1, 1);
        assert!(new.changes_since(&alternate).is_err());
        let mut bigger = grids(256, 192, 1);
        for row in &mut bigger.pixels {
            for i in (0..256).step_by(2) {
                row[i] = 2
            }
        }
        let diff = bigger.changes_since(&grids(256, 192, 1)).unwrap();
        assert!(diff.len() > 1 && diff.iter().all(|(_, s)| s.len() <= 238));
        assert_eq!(
            diff.iter()
                .map(|(_, s)| s.split(',').count())
                .sum::<usize>(),
            128
        );
        assert!(bigger.areas(2).iter().all(|s| s.len() <= 240));
    }
    #[test]
    fn grouping_and_missing_fill() {
        let g = Grid::parse(
            &serde_json::from_str(include_str!("../tests/mac/pixel-cat.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(g.full_range(), "A1:AF32");
        assert_eq!(g.colors.len(), 6);
        let batches = g
            .colors
            .keys()
            .flat_map(|c| g.areas(*c))
            .collect::<Vec<_>>();
        assert!(batches.len() < 14 && batches.iter().all(|s| s.len() <= 240));
        let rgb = |x: usize, y: usize| -> [u8; 3] {
            u32::from_str_radix(&g.colors[&g.pixels[y][x]], 16)
                .unwrap()
                .to_be_bytes()[1..]
                .try_into()
                .unwrap()
        };
        assert!(g.verify(rgb).is_ok());
        assert!(g.verify(|_, _| [0; 3]).is_err());
        assert!(g
            .verify(|x, y| if x + y == 0 { [0; 3] } else { rgb(x, y) })
            .is_err());
    }
}
