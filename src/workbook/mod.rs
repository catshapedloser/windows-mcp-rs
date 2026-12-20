//! Native .xlsx output. Each pixel is an editable, solid cell fill. No
//! embedded picture, external references, formulas or automation of an open file.
pub mod canvas;
mod verify;
pub use verify::verify;

/// Deterministic post-edit verification for spreadsheet cell/formula edits (`AF-35`).
pub fn verify_sheet_cell_edits(
    before: &[crate::pilot::table_verifier::CellState],
    after: &[crate::pilot::table_verifier::CellState],
    expected_edits: &[crate::pilot::table_verifier::ExpectedCellEdit],
    expected_row_delta: isize,
    before_rows: usize,
    after_rows: usize,
) -> crate::pilot::table_verifier::TableVerifyVerdict {
    crate::pilot::table_verifier::verify_table_edit(
        before,
        after,
        expected_edits,
        expected_row_delta,
        before_rows,
        after_rows,
    )
}

use crate::{
    grid::{address, Grid},
    tools::R,
};
use std::{
    fmt::Write as _,
    io::{Cursor, Write},
    path::Path,
};
use zip::write::SimpleFileOptions;

const TYPES: &str = r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#;
const ROOT: &str = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
const BOOK: &str = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><bookViews><workbookView activeTab="0"/></bookViews><sheets><sheet name="Pixel studio" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
const RELS: &str = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;

fn styles(grid: &Grid) -> (String, [usize; 256]) {
    let mut map = [0; 256];
    let mut xml = String::with_capacity(15000);
    write!(xml,r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="1"><font><sz val="11"/><name val="Calibri"/><family val="2"/></font></fonts><fills count="{}"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill>"#,grid.colors.len()+2).unwrap();
    for (i, (&key, rgb)) in grid.colors.iter().enumerate() {
        map[key as usize] = i + 1;
        write!(xml,r#"<fill><patternFill patternType="solid"><fgColor rgb="FF{rgb}"/><bgColor indexed="64"/></patternFill></fill>"#).unwrap();
    }
    write!(xml,r#"</fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="{}"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>"#,grid.colors.len()+1).unwrap();
    for i in 2..grid.colors.len() + 2 {
        write!(
            xml,
            r#"<xf numFmtId="0" fontId="0" fillId="{i}" borderId="0" xfId="0" applyFill="1"/>"#
        )
        .unwrap();
    }
    xml.push_str(r#"</cellXfs><cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#);
    (xml, map)
}

fn worksheet(grid: &Grid, ids: &[usize; 256]) -> String {
    let mut xml = String::with_capacity(grid.width * grid.height * 22);
    let end = address(grid.width - 1, grid.height - 1);
    // The measured Mac Calibri 11 digit width is six screen points. Round
    // the column and row to the same integer *before* applying zoom. Keep
    // room below the ribbon so tall drawings open with the bottom visible.
    let (width, height, zoom) = match (grid.width, grid.height) {
        (..=96, ..=44) => ("2.28515625", 14, 100),
        (..=140, ..=66) => ("1.6640625", 10, 100),
        (..=192, ..=96) => ("1.140625", 7, 100),
        _ => ("1.140625", 7, 45),
    };
    write!(xml,r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:{end}"/><sheetViews><sheetView showGridLines="0" showRowColHeaders="0" zoomScale="{zoom}" zoomScaleNormal="{zoom}" workbookViewId="0"><selection activeCell="A1" sqref="A1"/></sheetView></sheetViews><sheetFormatPr defaultRowHeight="{height}"/><cols><col min="1" max="{}" width="{width}" customWidth="1"/></cols><sheetData>"#,grid.width).unwrap();
    let mut names: Vec<_> = (0..grid.width).map(|x| address(x, 0)).collect();
    for name in &mut names {
        name.pop();
    }
    for (i, row) in grid.pixels.iter().enumerate() {
        let y = i + 1;
        write!(xml, r#"<row r="{y}" ht="{height}" customHeight="1">"#).unwrap();
        for (name, c) in names.iter().zip(row) {
            write!(xml, r#"<c r="{name}{y}" s="{}"/>"#, ids[*c as usize]).unwrap();
        }
        xml.push_str("</row>");
    }
    xml.push_str(r#"</sheetData><printOptions horizontalCentered="1"/><pageMargins left="0.25" right="0.25" top="0.25" bottom="0.25" header="0" footer="0"/><pageSetup orientation="landscape" fitToWidth="1" fitToHeight="1"/></worksheet>"#);
    xml
}
fn encode(grid: &Grid) -> R<Vec<u8>> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(1))
        .unix_permissions(0o600);
    let (palette, ids) = styles(grid);
    let sheet = worksheet(grid, &ids);
    for (path, xml) in [
        ("[Content_Types].xml", TYPES),
        ("_rels/.rels", ROOT),
        ("xl/workbook.xml", BOOK),
        ("xl/_rels/workbook.xml.rels", RELS),
        ("xl/styles.xml", &palette),
        ("xl/worksheets/sheet1.xml", &sheet),
    ] {
        zip.start_file(path, opts).map_err(|e| e.to_string())?;
        zip.write_all(br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#)
            .map_err(|e| e.to_string())?;
        zip.write_all(xml.as_bytes()).map_err(|e| e.to_string())?;
    }
    Ok(zip.finish().map_err(|e| e.to_string())?.into_inner())
}

pub fn preview(grid: &Grid) -> R<Vec<u8>> {
    render(grid, 1)
}
fn render(grid: &Grid, zoom: usize) -> R<Vec<u8>> {
    let mut pixels = Vec::with_capacity(grid.width * grid.height * zoom * zoom);
    let mut palette = Vec::new();
    let mut indices = [0u8; 256];
    for (i, (&index, rgb)) in grid.colors.iter().enumerate() {
        indices[index as usize] = i as u8;
        let rgb = u32::from_str_radix(rgb, 16)
            .map_err(|e| e.to_string())?
            .to_be_bytes();
        palette.extend_from_slice(&rgb[1..]);
    }
    for row in &grid.pixels {
        let start = pixels.len();
        for &v in row {
            pixels.extend(std::iter::repeat_n(indices[v as usize], zoom));
        }
        for _ in 1..zoom {
            pixels.extend_from_within(start..start + grid.width * zoom)
        }
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(
        &mut out,
        (grid.width * zoom) as u32,
        (grid.height * zoom) as u32,
    );
    encoder.set_color(png::ColorType::Indexed);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_palette(palette);
    encoder.set_filter(png::Filter::NoFilter);
    encoder.set_compression(png::Compression::Fast);
    {
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer
            .write_image_data(&pixels)
            .map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// Render and assemble in memory during partial recognition. A corrected
/// phrase can replace this object without touching the user's files.
pub struct Draft {
    grid: Grid,
    bytes: Vec<u8>,
    pub image: Vec<u8>,
}
impl Draft {
    pub fn from_grid(grid: Grid) -> R<Self> {
        if !(1..=256).contains(&grid.width)
            || !(1..=192).contains(&grid.height)
            || grid.pixels.len() != grid.height
            || grid.colors.is_empty()
            || grid
                .colors
                .values()
                .any(|c| c.len() != 6 || !c.bytes().all(|b| b.is_ascii_hexdigit()))
            || grid.pixels.iter().any(|row| {
                row.len() != grid.width || row.iter().any(|c| !grid.colors.contains_key(c))
            })
        {
            return Err("Invalid pixel layout".into());
        }
        let bytes = encode(&grid)?;
        let image = preview(&grid)?;
        Ok(Self { grid, bytes, image })
    }
    pub fn dimensions(&self) -> (usize, usize, usize) {
        (self.grid.width, self.grid.height, self.grid.colors.len())
    }
    /// Stage inside the export folder and verify the actual bytes before
    /// publishing a new name. A hard link cannot overwrite an existing file.
    pub fn save(&self, path: &Path, valid: impl Fn() -> bool) -> R<usize> {
        self.publish(path, &self.bytes, valid, |saved| verify(saved, &self.grid))
    }
    pub fn save_art(&self, path: &Path, valid: impl Fn() -> bool) -> R<usize> {
        let zoom = 8;
        let image = render(&self.grid, zoom)?;
        self.publish(path, &image, valid, |saved| {
            let mut reader = png::Decoder::new(Cursor::new(saved))
                .read_info()
                .map_err(|e| e.to_string())?;
            let mut bytes = vec![0; reader.output_buffer_size().ok_or("Invalid PNG size")?];
            let image = reader.next_frame(&mut bytes).map_err(|e| e.to_string())?;
            if image.width as usize != self.grid.width * zoom
                || image.height as usize != self.grid.height * zoom
                || image.color_type != png::ColorType::Indexed
            {
                return Err("Invalid drawing dimensions".into());
            }
            let colors = reader.info().palette.as_ref().ok_or("Missing palette")?;
            let expected: Vec<_> = self
                .grid
                .colors
                .values()
                .flat_map(|s| u32::from_str_radix(s, 16).unwrap().to_be_bytes()[1..].to_owned())
                .collect();
            if colors.as_ref() != expected.as_slice() {
                return Err("Missing drawing colors".into());
            }
            let mut ids = [0u8; 256];
            for (i, &code) in self.grid.colors.keys().enumerate() {
                ids[code as usize] = i as u8
            }
            for (y, line) in bytes.chunks_exact(image.width as usize).enumerate() {
                let expect = &self.grid.pixels[y / zoom];
                if line
                    .chunks_exact(zoom)
                    .zip(expect)
                    .any(|(segment, &index)| segment != [ids[index as usize]; 8])
                {
                    return Err("Saved drawing doesn't match".into());
                }
            }
            Ok(bytes.len())
        })
    }
    fn publish(
        &self,
        path: &Path,
        bytes: &[u8],
        valid: impl Fn() -> bool,
        check: impl FnOnce(&[u8]) -> R<usize>,
    ) -> R<usize> {
        use std::fs;
        if !valid() {
            return Err("Canceled".into());
        }
        let root = path.parent().ok_or("No output folder")?;
        fs::create_dir_all(root).map_err(|e| e.to_string())?;
        if !fs::symlink_metadata(root).is_ok_and(|v| v.file_type().is_dir()) {
            return Err("Choose a local export folder".into());
        }
        let stage = root.join(format!(".{}.partial", crate::util::rand_token(18)));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&stage).map_err(|e| e.to_string())?;
        let result = (|| {
            file.write_all(bytes)
                .and_then(|_| file.sync_data())
                .map_err(|e| e.to_string())?;
            drop(file);
            if !valid() {
                return Err("Canceled".into());
            }
            let saved = fs::read(&stage).map_err(|e| e.to_string())?;
            if saved != bytes {
                return Err("Workbook changed while saving".into());
            }
            let count = check(&saved)?;
            if !valid() {
                return Err("Canceled".into());
            }
            fs::hard_link(&stage, path).map_err(|e| e.to_string())?;
            Ok(count)
        })();
        let _ = fs::remove_file(&stage);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn edits_roundtrip_without_a_drawing_or_macro() {
        let mut surface = canvas::Canvas::new(96, 64).unwrap();
        surface
            .paint("rectangle", "22AADD", &[3, 4, 54, 63])
            .unwrap();
        surface.paint("oval", "FF7399", &[40, 30, 17, 8]).unwrap();
        let d = Draft::from_grid(surface.grid()).unwrap();
        assert_eq!(verify(&d.bytes, &d.grid).unwrap(), 96 * 64);
        let archive = zip::ZipArchive::new(Cursor::new(&d.bytes)).unwrap();
        assert_eq!(archive.len(), 6);
        assert!(!archive
            .file_names()
            .map(Result::unwrap)
            .any(|p| p.contains("media") || p.contains("drawing") || p.contains("vba")));
    }
    #[test]
    fn no_overwrite_or_partial_publish() {
        let dir = std::env::temp_dir().join(format!("pilot-test-{}", crate::util::rand_token(13)));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("only.xlsx");
        let mut surface = canvas::Canvas::new(25, 21).unwrap();
        surface.paint("line", "1141CE", &[3, 5, 11, 10]).unwrap();
        let d = Draft::from_grid(surface.grid()).unwrap();
        let calls = std::cell::Cell::new(0);
        assert!(d
            .save(&path, || {
                calls.set(calls.get() + 1);
                calls.get() < 3
            })
            .is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::write(&path, b"keep").unwrap();
        assert!(d.save(&path, || true).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
