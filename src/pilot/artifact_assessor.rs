//! Independent Real-Artifact Assessor & 2-Pass Chamfer Reference-Overlay Diff (`AF-10`).
//!
//! Zero-LLM-token deterministic verifiers plugged into `TaskMachine`,
//! `GoalStore`, `--assess-artifact`, and `Screenshot(overlay_ref=...)`:
//! 1. Finished report auditor (`.docx`, `.xlsx`, `.md`, `.txt`, `.html`, `.csv`)
//!    catching `TODO`/`TBD`/`FIXME`/`{{...}}` placeholders, spreadsheet formula
//!    errors (`#REF!`, `#DIV/0!`, etc.), empty files, and missing required sections.
//! 2. Wavefront `.obj` 3D mesh sanity verifier catching empty meshes, `NaN`/`Inf`
//!    coordinates, out-of-range face indices, degenerate faces, and collapsed bboxes.
//! 3. O(W*H) Sobel + 2-pass 3-4 Chamfer Distance Transform silhouette alignment
//!    for reference-overlay verification against PNG reference images.

#![forbid(unsafe_code)]

use std::io::Read;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditIssue {
    pub kind: &'static str,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArtifactVerdict {
    Approved { summary: String },
    Blocked { issues: Vec<AuditIssue> },
}

const PLACEHOLDER_MARKERS: &[&str] = &[
    "todo",
    "tbd",
    "fixme",
    "lorem ipsum",
    "[insert",
    "[placeholder",
    "<placeholder>",
    "{{",
    "xxx_replace",
];

const SHEET_ERRORS: &[&str] = &[
    "#ref!", "#name?", "#div/0!", "#value!", "#n/a", "#num!", "#null!",
];

/// Audits extracted text lines from `.docx`, `.xlsx`, `.md`, `.txt`, `.csv`, or `.html`.
pub fn audit_report_text(lines: &[&str], required_sections: &[&str]) -> ArtifactVerdict {
    let mut issues = Vec::new();
    let mut non_empty_lines = 0usize;
    let joined_lower = lines.join("\n").to_ascii_lowercase();

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        non_empty_lines += 1;
        let low = trimmed.to_ascii_lowercase();
        for marker in PLACEHOLDER_MARKERS {
            if let Some(pos) = low.find(marker) {
                let is_short = matches!(*marker, "todo" | "tbd" | "fixme");
                let boundary_ok = if is_short {
                    let before_ok = pos == 0 || !low.as_bytes()[pos - 1].is_ascii_alphanumeric();
                    let end = pos + marker.len();
                    let after_ok = end >= low.len() || !low.as_bytes()[end].is_ascii_alphanumeric();
                    before_ok && after_ok
                } else {
                    true
                };
                if boundary_ok {
                    issues.push(AuditIssue {
                        kind: "unresolved_placeholder",
                        detail: format!("line {}: matched '{}'", idx + 1, marker),
                    });
                }
            }
        }
        for err in SHEET_ERRORS {
            if low.contains(err) {
                issues.push(AuditIssue {
                    kind: "spreadsheet_formula_error",
                    detail: format!("line {}: matched '{}'", idx + 1, err),
                });
            }
        }
    }

    if non_empty_lines == 0 {
        issues.push(AuditIssue {
            kind: "empty_deliverable",
            detail: "document contains zero non-empty text lines".into(),
        });
    }
    for sec in required_sections {
        if !joined_lower.contains(&sec.to_ascii_lowercase()) {
            issues.push(AuditIssue {
                kind: "missing_required_section",
                detail: format!("missing section '{}'", sec),
            });
        }
    }

    if issues.is_empty() {
        ArtifactVerdict::Approved {
            summary: format!("report verified clean ({non_empty_lines} lines, 0 placeholders/errors)"),
        }
    } else {
        ArtifactVerdict::Blocked { issues }
    }
}

/// Strips XML tags cleanly into plain text lines for OOXML (`.docx`/`.xlsx`) auditing.
fn strip_xml_to_lines(xml: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut in_tag = false;
    for ch in xml.chars() {
        match ch {
            '<' => {
                in_tag = true;
                if !cur.trim().is_empty() {
                    lines.push(std::mem::take(&mut cur).trim().to_owned());
                } else {
                    cur.clear();
                }
            }
            '>' => in_tag = false,
            c if !in_tag => cur.push(c),
            _ => {}
        }
    }
    if !cur.trim().is_empty() {
        lines.push(cur.trim().to_owned());
    }
    lines
}

/// Hard cap on decompressed bytes read from any single Office XML ZIP entry
/// (`.docx`/`.xlsx`) to defeat zip-bomb payloads while staying well above normal docs.
pub const MAX_XML_BYTES: u64 = 8 * 1024 * 1024;

/// Extracts plain text lines from `.docx` / `.xlsx` ZIP archives or UTF-8 text files.
pub fn audit_report_file(path: &Path, required_sections: &[&str]) -> ArtifactVerdict {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let owned_lines: Vec<String> = if matches!(ext.as_str(), "docx" | "xlsx") {
        let Ok(file) = std::fs::File::open(path) else {
            return ArtifactVerdict::Blocked {
                issues: vec![AuditIssue {
                    kind: "unreadable_artifact",
                    detail: format!("could not open {}", path.display()),
                }],
            };
        };
        let Ok(mut archive) = zip::ZipArchive::new(file) else {
            return ArtifactVerdict::Blocked {
                issues: vec![AuditIssue {
                    kind: "corrupt_office_zip",
                    detail: format!("invalid ZIP archive {}", path.display()),
                }],
            };
        };
        let mut extracted = Vec::new();
        for i in 0..archive.len() {
            let Ok(entry) = archive.by_index(i) else { continue };
            let Ok(name) = entry.name() else { continue };
            let name = name.into_owned();
            let relevant = (ext == "docx" && name == "word/document.xml")
                || (ext == "xlsx"
                    && (name == "xl/sharedStrings.xml"
                        || (name.starts_with("xl/worksheets/sheet") && name.ends_with(".xml"))));
            if !relevant {
                continue;
            }
            let mut xml = String::new();
            let mut limited = entry.take(MAX_XML_BYTES + 1);
            if limited.read_to_string(&mut xml).is_ok() {
                if xml.len() as u64 > MAX_XML_BYTES {
                    return ArtifactVerdict::Blocked {
                        issues: vec![AuditIssue {
                            kind: "oversized_xml_entry",
                            detail: format!(
                                "ZIP entry '{}' exceeds {} byte cap",
                                name, MAX_XML_BYTES
                            ),
                        }],
                    };
                }
                extracted.extend(strip_xml_to_lines(&xml));
            }
        }
        extracted
    } else {
        match std::fs::read_to_string(path) {
            Ok(raw) => raw.lines().map(str::to_owned).collect(),
            Err(e) => {
                return ArtifactVerdict::Blocked {
                    issues: vec![AuditIssue {
                        kind: "unreadable_artifact",
                        detail: format!("failed to read {}: {e}", path.display()),
                    }],
                };
            }
        }
    };
    let refs: Vec<&str> = owned_lines.iter().map(String::as_str).collect();
    audit_report_text(&refs, required_sections)
}

/// Pure-std Wavefront `.obj` 3D mesh sanity verifier.
pub fn audit_obj_mesh(obj_text: &str) -> ArtifactVerdict {
    let mut verts: Vec<[f64; 3]> = Vec::new();
    let mut faces = 0usize;
    let mut issues = Vec::new();
    let mut min_v = [f64::INFINITY; 3];
    let mut max_v = [f64::NEG_INFINITY; 3];

    for (line_no, raw) in obj_text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("v") => {
                let coords: Vec<f64> = parts.take(3).filter_map(|p| p.parse::<f64>().ok()).collect();
                if coords.len() != 3 || coords.iter().any(|c| !c.is_finite()) {
                    issues.push(AuditIssue {
                        kind: "invalid_vertex",
                        detail: format!("line {}: non-finite or malformed vertex", line_no + 1),
                    });
                    continue;
                }
                for a in 0..3 {
                    min_v[a] = min_v[a].min(coords[a]);
                    max_v[a] = max_v[a].max(coords[a]);
                }
                verts.push([coords[0], coords[1], coords[2]]);
            }
            Some("f") => {
                let mut count = 0usize;
                for tok in parts {
                    count += 1;
                    let idx_str = tok.split('/').next().unwrap_or("");
                    match idx_str.parse::<isize>() {
                        Ok(idx) if idx > 0 && (idx as usize) <= verts.len() => {}
                        Ok(idx) if idx < 0 && ((-idx) as usize) <= verts.len() => {}
                        _ => {
                            issues.push(AuditIssue {
                                kind: "oob_face_index",
                                detail: format!(
                                    "line {}: face index '{}' out of range (verts={})",
                                    line_no + 1,
                                    tok,
                                    verts.len()
                                ),
                            });
                        }
                    }
                }
                if count < 3 {
                    issues.push(AuditIssue {
                        kind: "degenerate_face",
                        detail: format!("line {}: face has < 3 vertices", line_no + 1),
                    });
                } else {
                    faces += 1;
                }
            }
            _ => {}
        }
    }

    if verts.is_empty() || faces == 0 {
        issues.push(AuditIssue {
            kind: "empty_mesh",
            detail: format!("verts={}, faces={}", verts.len(), faces),
        });
    } else {
        let ext = [max_v[0] - min_v[0], max_v[1] - min_v[1], max_v[2] - min_v[2]];
        let non_flat = ext.iter().filter(|&&d| d > 1e-5).count();
        if non_flat < 2 {
            issues.push(AuditIssue {
                kind: "collapsed_geometry",
                detail: format!(
                    "bounding box collapsed: extents=({:.4}, {:.4}, {:.4})",
                    ext[0], ext[1], ext[2]
                ),
            });
        }
    }

    if issues.is_empty() {
        ArtifactVerdict::Approved {
            summary: format!(
                "mesh verified ({} verts, {} faces, bbox {:.2}x{:.2}x{:.2})",
                verts.len(),
                faces,
                max_v[0] - min_v[0],
                max_v[1] - min_v[1],
                max_v[2] - min_v[2]
            ),
        }
    } else {
        ArtifactVerdict::Blocked { issues }
    }
}

/// Dispatches an artifact file path by extension (`.obj`, frame-budget `.json`, or report documents).
pub fn assess_artifact_path(path: &Path, required_sections: &[&str]) -> ArtifactVerdict {
    if !path.is_file() {
        return ArtifactVerdict::Blocked {
            issues: vec![AuditIssue {
                kind: "missing_artifact",
                detail: format!("artifact not found: {}", path.display()),
            }],
        };
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "obj" {
        match std::fs::read_to_string(path) {
            Ok(txt) => audit_obj_mesh(&txt),
            Err(e) => ArtifactVerdict::Blocked {
                issues: vec![AuditIssue {
                    kind: "unreadable_artifact",
                    detail: format!("failed to read {}: {e}", path.display()),
                }],
            },
        }
    } else if ext == "json" {
        match std::fs::read_to_string(path) {
            Ok(txt) if txt.contains("\"frame_times_ms\"") => {
                match super::visual_qa::audit_frame_budget_json(&txt) {
                    Ok(report) if report.passed => ArtifactVerdict::Approved {
                        summary: format!(
                            "frame budget verified ({} samples, p50={:.2}ms, p95={:.2}ms, p99={:.2}ms, hitches={}, dt_drift={:.2}%, angles={})",
                            report.sample_count,
                            report.p50_ms,
                            report.p95_ms,
                            report.p99_ms,
                            report.hitches_gt_16ms,
                            report.dt_drift_pct,
                            report.angles_verified
                        ),
                    },
                    Ok(report) => ArtifactVerdict::Blocked {
                        issues: report
                            .failures
                            .into_iter()
                            .map(|detail| AuditIssue {
                                kind: "frame_budget_failed",
                                detail,
                            })
                            .collect(),
                    },
                    Err(detail) => ArtifactVerdict::Blocked {
                        issues: vec![AuditIssue {
                            kind: "invalid_frame_telemetry",
                            detail,
                        }],
                    },
                }
            }
            Ok(_) => audit_report_file(path, required_sections),
            Err(e) => ArtifactVerdict::Blocked {
                issues: vec![AuditIssue {
                    kind: "unreadable_artifact",
                    detail: format!("failed to read {}: {e}", path.display()),
                }],
            },
        }
    } else {
        audit_report_file(path, required_sections)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SilhouetteAlignment {
    pub score: f64,
    pub mean_edge_dist_px: f64,
}

fn chamfer_distance_px(mask: &[u8], w: usize, h: usize) -> Vec<f32> {
    const INF: u32 = 1_000_000;
    let mut d = vec![INF; w * h];
    for i in 0..(w * h) {
        if mask[i] != 0 {
            d[i] = 0;
        }
    }
    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            let mut best = d[idx];
            if x > 0 {
                best = best.min(d[idx - 1].saturating_add(3));
            }
            if y > 0 {
                best = best.min(d[idx - w].saturating_add(3));
                if x > 0 {
                    best = best.min(d[idx - w - 1].saturating_add(4));
                }
                if x + 1 < w {
                    best = best.min(d[idx - w + 1].saturating_add(4));
                }
            }
            d[idx] = best;
        }
    }
    for y in (0..h).rev() {
        for x in (0..w).rev() {
            let idx = y * w + x;
            let mut best = d[idx];
            if x + 1 < w {
                best = best.min(d[idx + 1].saturating_add(3));
            }
            if y + 1 < h {
                best = best.min(d[idx + w].saturating_add(3));
                if x > 0 {
                    best = best.min(d[idx + w - 1].saturating_add(4));
                }
                if x + 1 < w {
                    best = best.min(d[idx + w + 1].saturating_add(4));
                }
            }
            d[idx] = best;
        }
    }
    d.into_iter().map(|v| (v as f32) / 3.0).collect()
}

/// Computes Sobel edges + symmetric 2-pass 3-4 Chamfer silhouette alignment.
pub fn sobel_chamfer_alignment(
    render: &[u8],
    reference: &[u8],
    w: usize,
    h: usize,
    edge_thresh: i32,
) -> SilhouetteAlignment {
    if render.len() != w * h || reference.len() != w * h || w < 3 || h < 3 {
        return SilhouetteAlignment {
            score: 0.0,
            mean_edge_dist_px: f64::INFINITY,
        };
    }
    let edges = |img: &[u8]| -> Vec<u8> {
        let mut e = vec![0u8; w * h];
        for y in 1..(h - 1) {
            for x in 1..(w - 1) {
                let p = |dx: isize, dy: isize| -> i32 {
                    img[((y as isize + dy) as usize) * w + ((x as isize + dx) as usize)] as i32
                };
                let gx = -p(-1, -1) + p(1, -1) - 2 * p(-1, 0) + 2 * p(1, 0) - p(-1, 1) + p(1, 1);
                let gy = -p(-1, -1) - 2 * p(0, -1) - p(1, -1) + p(-1, 1) + 2 * p(0, 1) + p(1, 1);
                if gx.abs() + gy.abs() >= edge_thresh {
                    e[y * w + x] = 1;
                }
            }
        }
        e
    };

    let er = edges(render);
    let ef = edges(reference);
    let dt_f = chamfer_distance_px(&ef, w, h);
    let dt_r = chamfer_distance_px(&er, w, h);

    let (mut sum_r, mut cnt_r) = (0.0_f64, 0usize);
    let (mut sum_f, mut cnt_f) = (0.0_f64, 0usize);
    for i in 0..(w * h) {
        if er[i] != 0 {
            sum_r += dt_f[i] as f64;
            cnt_r += 1;
        }
        if ef[i] != 0 {
            sum_f += dt_r[i] as f64;
            cnt_f += 1;
        }
    }
    if cnt_r == 0 && cnt_f == 0 {
        return SilhouetteAlignment {
            score: 1.0,
            mean_edge_dist_px: 0.0,
        };
    }
    if cnt_r == 0 || cnt_f == 0 {
        return SilhouetteAlignment {
            score: 0.0,
            mean_edge_dist_px: w.max(h) as f64,
        };
    }
    let mean_dist = 0.5 * ((sum_r / cnt_r as f64) + (sum_f / cnt_f as f64));
    let scale = (w.min(h) as f64) * 0.08;
    let score = (-mean_dist / scale.max(1.0)).exp().clamp(0.0, 1.0);
    SilhouetteAlignment {
        score,
        mean_edge_dist_px: mean_dist,
    }
}

fn resample_gray(src: &[u8], sw: usize, sh: usize, tw: usize, th: usize) -> Vec<u8> {
    let mut out = vec![0u8; tw * th];
    if sw == 0 || sh == 0 {
        return out;
    }
    for y in 0..th {
        let sy = (y * sh) / th;
        for x in 0..tw {
            let sx = (x * sw) / tw;
            out[y * tw + x] = src[sy * sw + sx];
        }
    }
    out
}

/// Decodes a PNG file into grayscale luminance bytes `(gray, width, height)`.
pub fn decode_png_grayscale(path: &Path) -> Result<(Vec<u8>, usize, usize), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().map_err(|e| format!("png decode: {e}"))?;
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
    let info = reader.next_frame(&mut buf).map_err(|e| format!("png frame: {e}"))?;
    let bytes = &buf[..info.buffer_size()];
    let w = info.width as usize;
    let h = info.height as usize;
    let mut gray = Vec::with_capacity(w * h);
    match info.color_type {
        png::ColorType::Grayscale => gray.extend_from_slice(&bytes[..(w * h).min(bytes.len())]),
        png::ColorType::GrayscaleAlpha => {
            for px in bytes.chunks_exact(2).take(w * h) {
                gray.push(px[0]);
            }
        }
        png::ColorType::Rgb => {
            for px in bytes.chunks_exact(3).take(w * h) {
                let lum = (u16::from(px[0]) * 77 + u16::from(px[1]) * 150 + u16::from(px[2]) * 29) >> 8;
                gray.push(lum as u8);
            }
        }
        png::ColorType::Rgba => {
            for px in bytes.chunks_exact(4).take(w * h) {
                let lum = (u16::from(px[0]) * 77 + u16::from(px[1]) * 150 + u16::from(px[2]) * 29) >> 8;
                gray.push(lum as u8);
            }
        }
        other => return Err(format!("unsupported PNG color type {other:?}")),
    }
    gray.resize(w * h, 0);
    Ok((gray, w, h))
}

/// Compares a live BGRA capture buffer against a PNG reference image on disk using
/// normalized 256x256 Sobel + 2-pass Chamfer alignment (`Screenshot(overlay_ref=...)`).
pub fn compare_bgra_against_png_ref(
    bgra: &[u8],
    w: usize,
    h: usize,
    ref_png_path: &Path,
) -> Result<SilhouetteAlignment, String> {
    if w == 0 || h == 0 || bgra.len() < w * h * 4 {
        return Err("invalid BGRA capture buffer".into());
    }
    let mut cap_gray = Vec::with_capacity(w * h);
    for px in bgra.chunks_exact(4).take(w * h) {
        let lum = (u16::from(px[2]) * 77 + u16::from(px[1]) * 150 + u16::from(px[0]) * 29) >> 8;
        cap_gray.push(lum as u8);
    }
    let (ref_gray, rw, rh) = decode_png_grayscale(ref_png_path)?;
    let cap_256 = resample_gray(&cap_gray, w, h, 256, 256);
    let ref_256 = resample_gray(&ref_gray, rw, rh, 256, 256);
    Ok(sobel_chamfer_alignment(&cap_256, &ref_256, 256, 256, 160))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn report_auditor_catches_placeholders_sheet_errors_and_real_docx_zip() {
        let dirty = [
            "# Q4 Revenue Report",
            "Executive Summary: Revenue reached $1.4M.",
            "Forecast: TODO fill after meeting",
            "Row 14 total: #REF!",
            "Owner: {{owner_name}}",
        ];
        match audit_report_text(&dirty, &["Executive Summary", "Appendix"]) {
            ArtifactVerdict::Blocked { issues } => {
                assert!(issues.iter().any(|i| i.kind == "unresolved_placeholder"));
                assert!(issues.iter().any(|i| i.kind == "spreadsheet_formula_error"));
                assert!(issues.iter().any(|i| i.kind == "missing_required_section"));
                assert_eq!(issues.len(), 4);
            }
            other => panic!("expected Blocked, got {other:?}"),
        }

        let clean = [
            "# Q4 Revenue Report",
            "Executive Summary: Revenue reached $1.4M with custody controls verified.",
            "Appendix: All 14 ledger rows reconciled to zero variance.",
        ];
        assert!(matches!(
            audit_report_text(&clean, &["Executive Summary", "Appendix"]),
            ArtifactVerdict::Approved { .. }
        ));

        // Real .docx ZIP extraction test
        let td = std::env::temp_dir().join(format!("wmcp-assessor-docx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();
        let docx = td.join("report.docx");
        {
            let f = std::fs::File::create(&docx).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("word/document.xml", opts).unwrap();
            zw.write_all(b"<w:document><w:body><w:p><w:t>Executive Summary</w:t></w:p><w:p><w:t>TBD revenue figure</w:t></w:p></w:body></w:document>").unwrap();
            zw.finish().unwrap();
        }
        assert!(matches!(
            assess_artifact_path(&docx, &["Executive Summary"]),
            ArtifactVerdict::Blocked { .. }
        ));
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn obj_mesh_auditor_accepts_valid_mesh_and_blocks_broken_mesh() {
        let good = "v 0 0 0\nv 1 0 0\nv 1 0 1\nv 0 0 1\nv 0.5 1.2 0.5\nf 1 2 5\nf 2 3 5\nf 3 4 5\nf 4 1 5\nf 1 2 3 4\n";
        assert!(matches!(audit_obj_mesh(good), ArtifactVerdict::Approved { .. }));

        let broken = "v 0 0 0\nv NaN 1 0\nf 1 99 3\n";
        match audit_obj_mesh(broken) {
            ArtifactVerdict::Blocked { issues } => {
                assert!(issues.iter().any(|i| i.kind == "invalid_vertex"));
                assert!(issues.iter().any(|i| i.kind == "oob_face_index"));
            }
            other => panic!("expected Blocked, got {other:?}"),
        }
    }

    #[test]
    fn chamfer_silhouette_is_strictly_monotonic_and_decodes_real_png() {
        let (w, h) = (256usize, 256usize);
        let draw = |dx: isize, dy: isize| -> Vec<u8> {
            let mut img = vec![20u8; w * h];
            for y in 0..h {
                for x in 0..w {
                    let rx = x as isize - (128 + dx);
                    let ry = y as isize - (128 + dy);
                    let in_head = rx * rx + ry * ry <= 48 * 48;
                    let in_ear_l = (rx + 28).abs() <= 14 && (-72..=-32).contains(&ry);
                    let in_ear_r = (rx - 28).abs() <= 14 && (-72..=-32).contains(&ry);
                    if in_head || in_ear_l || in_ear_r {
                        img[y * w + x] = 230;
                    }
                }
            }
            img
        };

        let ref_img = draw(0, 0);
        let a0 = sobel_chamfer_alignment(&draw(0, 0), &ref_img, w, h, 180);
        let a4 = sobel_chamfer_alignment(&draw(4, 2), &ref_img, w, h, 180);
        let a12 = sobel_chamfer_alignment(&draw(12, 6), &ref_img, w, h, 180);
        let a28 = sobel_chamfer_alignment(&draw(28, 18), &ref_img, w, h, 180);
        assert!(a0.score > 0.99 && a0.mean_edge_dist_px < 0.01);
        assert!(a0.score > a4.score && a4.score > a12.score && a12.score > a28.score);
        assert!(a28.score < 0.45);

        // Verify real PNG encode/decode + BGRA comparison round-trip
        let td = std::env::temp_dir().join(format!("wmcp-assessor-png-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();
        let ref_png = td.join("ref.png");
        {
            let file = std::fs::File::create(&ref_png).unwrap();
            let mut enc = png::Encoder::new(file, w as u32, h as u32);
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(&ref_img).unwrap();
        }
        let mut bgra = Vec::with_capacity(w * h * 4);
        for &g in &ref_img {
            bgra.extend_from_slice(&[g, g, g, 255]);
        }
        let live = compare_bgra_against_png_ref(&bgra, w, h, &ref_png).unwrap();
        assert!(live.score > 0.99 && live.mean_edge_dist_px < 0.1);
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn rejects_oversized_office_xml_zip_bomb() {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!(
            "pilot_zip_bomb_test_{}.docx",
            std::process::id()
        ));
        {
            let file = std::fs::File::create(&path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zw.start_file("word/document.xml", opts).unwrap();
            let chunk = "<w:p><w:t>AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA</w:t></w:p>";
            let repeats = (MAX_XML_BYTES as usize / chunk.len()) + 128;
            for _ in 0..repeats {
                zw.write_all(chunk.as_bytes()).unwrap();
            }
            zw.finish().unwrap();
        }
        let verdict = audit_report_file(&path, &[]);
        let _ = std::fs::remove_file(&path);
        match verdict {
            ArtifactVerdict::Blocked { issues } => {
                assert!(
                    issues.iter().any(|i| i.kind == "oversized_xml_entry"),
                    "expected oversized_xml_entry, got {issues:?}"
                );
            }
            other => panic!("expected Blocked on oversized XML entry, got {other:?}"),
        }
    }

    #[test]
    fn assess_artifact_path_audits_frame_budget_json_and_blocks_regressions() {
        let td = std::env::temp_dir().join(format!("wmcp-assessor-vqa-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();

        let good_json = td.join("sweep_ok.json");
        std::fs::write(
            &good_json,
            r#"{"app":"Roblox Studio","frame_times_ms":[2.3,2.6,3.0,3.4,3.8,4.1],"result_at_60hz":120.0,"result_at_240hz":120.6,"angles_verified":7}"#,
        )
        .unwrap();
        match assess_artifact_path(&good_json, &[]) {
            ArtifactVerdict::Approved { summary } => {
                assert!(summary.contains("frame budget verified"), "got {summary}");
                assert!(summary.contains("angles=7"), "got {summary}");
            }
            other => panic!("expected Approved, got {other:?}"),
        }

        let bad_json = td.join("sweep_regressed.json");
        std::fs::write(
            &bad_json,
            r#"{"app":"Blender","frame_times_ms":[2.5,24.8,3.1],"result_at_60hz":100.0,"result_at_240hz":116.0,"angles_verified":1}"#,
        )
        .unwrap();
        match assess_artifact_path(&bad_json, &[]) {
            ArtifactVerdict::Blocked { issues } => {
                assert!(issues.iter().all(|i| i.kind == "frame_budget_failed"));
                assert!(issues.iter().any(|i| i.detail.contains("hitch")));
                assert!(issues.iter().any(|i| i.detail.contains("dt-invariance")));
                assert!(issues.iter().any(|i| i.detail.contains("middle_drag")));
            }
            other => panic!("expected Blocked, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&td);
    }
}
