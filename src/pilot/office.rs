//! Read saved document text and worksheet values. No disk extraction,
//! formula evaluation, embedded object, external relationship or macro access.
use quick_xml::{events::Event, Reader};
use std::io::{Cursor, Read, Write};
const MEMBER: u64 = 4 * 1024 * 1024;
const MAX: usize = 48_000;
type Archive<'a> = zip::ZipArchive<Cursor<&'a [u8]>>;
type R<T> = Result<T, ()>;
fn member(zip: &mut Archive<'_>, name: &str) -> R<String> {
    let file = zip.by_name(name).map_err(|_| ())?;
    if file.size() > MEMBER {
        return Err(());
    }
    let mut body = String::new();
    file.take(MEMBER + 1)
        .read_to_string(&mut body)
        .map_err(|_| ())?;
    if body.len() as u64 > MEMBER {
        return Err(());
    }
    Ok(body)
}
#[derive(PartialEq, Clone, Copy)]
enum Mode {
    Word,
    Strings,
    Cells,
}
fn strings(body: &str, mode: Mode, table: &[String]) -> R<Vec<String>> {
    let mut rows = vec![];
    let mut inside = false;
    let mut shared = false;
    let mut value = String::new();
    let mut row = String::new();
    let mut place = String::new();
    let mut bytes = 0;
    let mut xml = Reader::from_str(body);
    loop {
        match xml.read_event().map_err(|_| ())? {
            Event::DocType(_) => return Err(()),
            Event::Start(node) => match node.local_name().as_ref() {
                "t" => inside = true,
                "v" if mode == Mode::Cells => inside = true,
                "c" if mode == Mode::Cells => {
                    shared = false;
                    place.clear();
                    value.clear();
                    for attr in node.attributes() {
                        let a = attr.map_err(|_| ())?;
                        match a.key.as_ref() {
                            "t" => shared = a.value.as_ref() == "s",
                            "r" => {
                                place = a.value.as_ref()
                                    .chars()
                                    .filter(|c| c.is_ascii_alphanumeric())
                                    .take(12)
                                    .collect()
                            }
                            _ => (),
                        }
                    }
                }
                _ => (),
            },
            Event::Text(t) if inside => value.push_str(t.as_ref()),
            Event::GeneralRef(r) if inside => {
                let t = r.as_ref();
                let entity = format!("&{t};");
                value.push_str(&quick_xml::escape::unescape(&entity).map_err(|_| ())?);
            }
            Event::Empty(t)
                if mode == Mode::Word && matches!(t.local_name().as_ref(), "tab" | "br") =>
            {
                value.push(' ')
            }
            Event::End(t) => match t.local_name().as_ref() {
                "t" | "v" => inside = false,
                "c" if mode == Mode::Cells => {
                    let saved = if shared {
                        table
                            .get(value.trim().parse::<usize>().map_err(|_| ())?)
                            .ok_or(())?
                    } else {
                        &value
                    };
                    if !saved.trim().is_empty() {
                        if !row.is_empty() {
                            row.push_str("    ")
                        }
                        row.push_str(&place);
                        row.push(' ');
                        row.push_str(saved);
                    }
                    if row.len() > MAX {
                        break;
                    }
                }
                name if matches!(
                    (name, mode),
                    ("row", Mode::Cells) | ("si", Mode::Strings) | ("p", Mode::Word)
                ) =>
                {
                    let s = if mode == Mode::Cells {
                        std::mem::take(&mut row)
                    } else {
                        std::mem::take(&mut value)
                    };
                    if mode == Mode::Strings || !s.trim().is_empty() {
                        bytes += s.len() + 1;
                        rows.push(s);
                        if rows.len() > 50_000 || (mode != Mode::Strings && bytes > MAX) {
                            break;
                        }
                    }
                }
                _ => (),
            },
            Event::Eof => break,
            _ => (),
        }
    }
    Ok(rows)
}
fn extract(bytes: &[u8], kind: &str) -> R<String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| ())?;
    if zip.len() > 4096 {
        return Err(());
    }
    let mut result = String::new();
    match kind {
        "docx" => {
            result = strings(&member(&mut zip, "word/document.xml")?, Mode::Word, &[])?.join("\n")
        }
        "xlsx" => {
            let table = if zip.index_for_name("xl/sharedStrings.xml").is_some() {
                strings(
                    &member(&mut zip, "xl/sharedStrings.xml")?,
                    Mode::Strings,
                    &[],
                )?
            } else {
                vec![]
            };
            for n in 1..=8 {
                let name = format!("xl/worksheets/sheet{n}.xml");
                if zip.index_for_name(&name).is_none() {
                    continue;
                }
                let rows = strings(&member(&mut zip, &name)?, Mode::Cells, &table)?;
                if !rows.is_empty() {
                    result.push_str(&format!("Sheet {n}\n{}\n", rows.join("\n")))
                }
                if result.len() > MAX {
                    break;
                }
            }
        }
        _ => return Err(()),
    }
    if result.is_empty() {
        return Err(());
    }
    Ok(result.chars().take(MAX).collect())
}
pub fn run(kind: &str) -> R<()> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(32 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() > 32 * 1024 * 1024 {
        return Err(());
    }
    let text = extract(&bytes, kind)?;
    std::io::stdout()
        .lock()
        .write_all(text.as_bytes())
        .map_err(|_| ())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_only_document_text_and_saved_values() {
        let text=strings("<w:p><w:t>North &amp; west</w:t><w:tab/><w:t>region</w:t><w:instrText>ignore</w:instrText></w:p>",Mode::Word,&[]).unwrap();
        assert_eq!(text, ["North & west region"]);
        let names = strings("<si><t>Out</t><t>age</t></si>", Mode::Strings, &[]).unwrap();
        let rows = strings(
            r#"<row><c r="A1" t="s"><v>0</v></c><c r="B1"><f>1+1</f><v>2</v></c></row>"#,
            Mode::Cells,
            &names,
        )
        .unwrap();
        assert_eq!(rows, ["A1 Outage    B1 2"]);
        assert!(strings("<!DOCTYPE data><w:p/>", Mode::Word, &[]).is_err());
    }
}
