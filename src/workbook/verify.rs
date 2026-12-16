//! Independent verification of the package actually saved by Excel. Only read
//! bounded XML members from the newly created file. Never extract to disk.
use crate::{
    grid::{address, Grid},
    tools::R,
};
use quick_xml::{
    events::{BytesStart, Event},
    Reader,
};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read},
};

fn attr(node: &BytesStart<'_>, key: &str) -> Option<String> {
    node.try_get_attribute(key)
        .ok()??
        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
        .ok()
        .map(|s| s.into_owned())
}
fn load(archive: &mut zip::ZipArchive<Cursor<&[u8]>>, key: &str) -> R<String> {
    let file = archive.by_name(key).map_err(|e| e.to_string())?;
    if file.size() > 4_194_304 {
        return Err("oversized sheet".into());
    }
    let mut s = String::new();
    file.take(4_194_305)
        .read_to_string(&mut s)
        .map_err(|e| e.to_string())?;
    if s.len() > 4_194_304 {
        return Err("invalid worksheet size".into());
    }
    Ok(s)
}
pub fn verify(bytes: &[u8], grid: &Grid) -> R<usize> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let styles = load(&mut zip, "xl/styles.xml")?;
    let sheet = load(&mut zip, "xl/worksheets/sheet1.xml")?;
    verify_xml(&styles, &sheet, grid)
}
fn verify_xml(styles: &str, sheet: &str, grid: &Grid) -> R<usize> {
    let mut reader = Reader::from_str(styles);
    let mut fills = Vec::new();
    let mut styles = Vec::new();
    let mut scope = "";
    let mut solid = false;
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Start(n) | Event::Empty(n) => match n.local_name().as_ref() {
                "fills" => scope = "fills",
                "cellXfs" => scope = "cellXfs",
                "fill" if scope == "fills" => {
                    fills.push(None);
                    solid = false;
                }
                "patternFill" if scope == "fills" => {
                    solid = attr(&n, "patternType").as_deref() == Some("solid")
                }
                "fgColor" if scope == "fills" && solid => {
                    *fills.last_mut().ok_or("color outside fill")? = attr(&n, "rgb");
                }
                "xf" if scope == "cellXfs" => {
                    styles.push(attr(&n, "fillId").and_then(|s| s.parse::<usize>().ok()))
                }
                _ => {}
            },
            Event::End(n) if n.local_name().as_ref() == scope => scope = "",
            Event::Eof => break,
            _ => {}
        }
    }
    let mut cells = BTreeMap::new();
    let mut reader = Reader::from_str(sheet);
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Start(n) | Event::Empty(n) => match n.local_name().as_ref() {
                "c" => {
                    let a = attr(&n, "r").ok_or("missing cell address")?;
                    let rgb = attr(&n, "s")
                        .and_then(|s| s.parse::<usize>().ok())
                        .and_then(|i| styles.get(i).copied().flatten())
                        .and_then(|i| fills.get(i))
                        .and_then(Option::as_deref);
                    if cells.insert(a, rgb).is_some() {
                        return Err("duplicate cell".into());
                    }
                }
                "v" | "f" | "is" => return Err("unexpected content in blank grid".into()),
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    for (y, row) in grid.pixels.iter().enumerate() {
        for (x, c) in row.iter().enumerate() {
            let a = address(x, y);
            let expected = format!("FF{}", grid.colors[c]);
            if cells.get(&a).copied().flatten() != Some(expected.as_str()) {
                return Err(format!("saved workbook has a different fill at {a}"));
            }
        }
    }
    Ok(grid.width * grid.height)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn correct_count_wrong_cell_fails() {
        let g = Grid::parse(
            &serde_json::json!({"rows":["ab","ba"],"palette":{"a":"000000","b":"FF4500"}}),
        )
        .unwrap();
        let s = r#"<styleSheet><fills><fill><patternFill patternType="solid"><fgColor rgb="FF000000"/></patternFill></fill><fill><patternFill patternType="solid"><fgColor rgb="FFFF4500"/></patternFill></fill></fills><cellXfs><xf fillId="0"/><xf fillId="1"/></cellXfs></styleSheet>"#;
        let w = r#"<worksheet><c r="A1" s="0"/><c r="B1" s="1"/><c r="A2" s="1"/><c r="B2" s="0"/></worksheet>"#;
        assert_eq!(verify_xml(s, w, &g).unwrap(), 4);
        assert!(verify_xml(s, &w.replace("B2", "C2"), &g).is_err());
        assert!(verify_xml(&s.replace("FF4500", "FFFF00"), w, &g).is_err());
    }
}
