//! Deterministic Spreadsheet Cell & Formula Semantic Verifier (`AF-35`).
//!
//! Catches silent spreadsheet corruption before Pilot marks a table edit `done`:
//! - Formula clobbering (overwriting `=SUM(...)` with a literal value or deleting it).
//! - All 9 Excel/Sheets formula error tokens (`#REF!`, `#DIV/0!`, `#VALUE!`,
//!   `#NAME?`, `#N/A`, `#NUM!`, `#NULL!`, `#SPILL!`, `#CALC!`).
//! - Value mismatch with exact numeric + accounting-negative tolerance
//!   (e.g., `($150.00)` == `-150.0`, `$1,250.00` == `1250.0`, `42.5%` == `42.5`).
//! - Unintended neighbor cell mutations outside expected edit targets.
//! - Row-count drift (unexpected row drops or duplicates).

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellState {
    pub coord: String,
    pub display_value: String,
    pub formula: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedCellEdit {
    pub coord: String,
    pub expected_value: String,
    pub allow_formula_overwrite: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableDefectKind {
    FormulaClobbered,
    FormulaErrorIntroduced,
    ExpectedValueMismatch,
    UnintendedNeighborMutation,
    RowCountDrift,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableDefect {
    pub kind: TableDefectKind,
    pub coord: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum TableVerifyVerdict {
    Passed {
        verified_edits: usize,
        preserved_formulas: usize,
    },
    Failed {
        defects: Vec<TableDefect>,
    },
}

const EXCEL_ERRORS: &[&str] = &[
    "#REF!", "#DIV/0!", "#VALUE!", "#NAME?", "#N/A", "#NUM!", "#NULL!", "#SPILL!", "#CALC!",
];

pub fn is_formula_error(val: &str) -> bool {
    let trimmed = val.trim();
    let upper = trimmed.to_ascii_uppercase();
    EXCEL_ERRORS.iter().any(|e| upper == *e)
}

fn normalize_coord(coord: &str) -> String {
    coord.trim().to_ascii_uppercase()
}

fn parse_numeric_tolerant(raw: &str) -> Option<f64> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let accounting_neg = s.starts_with('(') && s.ends_with(')') && s.len() >= 3;
    if accounting_neg {
        s = s[1..s.len() - 1].trim();
    }
    let cleaned: String = s
        .chars()
        .filter(|c| !matches!(c, ',' | '$' | '%' | ' '))
        .collect();
    let v = cleaned.parse::<f64>().ok()?;
    if !v.is_finite() {
        return None;
    }
    Some(if accounting_neg { -v.abs() } else { v })
}

fn values_match(expected: &str, actual: &str) -> bool {
    if expected.trim() == actual.trim() {
        return true;
    }
    match (parse_numeric_tolerant(expected), parse_numeric_tolerant(actual)) {
        (Some(e), Some(a)) => (e - a).abs() <= 1e-6,
        _ => false,
    }
}

pub fn verify_table_edit(
    before: &[CellState],
    after: &[CellState],
    expected_edits: &[ExpectedCellEdit],
    expected_row_delta: isize,
    before_rows: usize,
    after_rows: usize,
) -> TableVerifyVerdict {
    let mut defects = Vec::new();
    let mut before_map: HashMap<String, &CellState> = HashMap::with_capacity(before.len());
    for c in before {
        before_map.insert(normalize_coord(&c.coord), c);
    }
    let mut after_map: HashMap<String, &CellState> = HashMap::with_capacity(after.len());
    for c in after {
        after_map.insert(normalize_coord(&c.coord), c);
    }

    let expected_after_rows = (before_rows as isize + expected_row_delta).max(0) as usize;
    if after_rows != expected_after_rows {
        defects.push(TableDefect {
            kind: TableDefectKind::RowCountDrift,
            coord: "SHEET".into(),
            detail: format!("expected {expected_after_rows} rows, observed {after_rows}"),
        });
    }

    let mut edit_coords: HashSet<String> = HashSet::with_capacity(expected_edits.len());
    let mut verified_edits = 0usize;

    for ed in expected_edits {
        let key = normalize_coord(&ed.coord);
        edit_coords.insert(key.clone());
        let before_cell = before_map.get(&key).copied();
        let after_cell = after_map.get(&key).copied();

        if let Some(bc) = before_cell {
            if bc.formula.as_deref().is_some_and(|f| f.trim().starts_with('='))
                && !ed.allow_formula_overwrite
            {
                let still_formula = after_cell
                    .and_then(|ac| ac.formula.as_deref())
                    .is_some_and(|f| f.trim().starts_with('='));
                if !still_formula {
                    defects.push(TableDefect {
                        kind: TableDefectKind::FormulaClobbered,
                        coord: key.clone(),
                        detail: "formula replaced with literal or deleted".into(),
                    });
                    continue;
                }
            }
        }

        match after_cell {
            Some(ac) => {
                if is_formula_error(&ac.display_value) {
                    defects.push(TableDefect {
                        kind: TableDefectKind::FormulaErrorIntroduced,
                        coord: key.clone(),
                        detail: format!("cell evaluated to {}", ac.display_value.trim()),
                    });
                } else if !values_match(&ed.expected_value, &ac.display_value) {
                    defects.push(TableDefect {
                        kind: TableDefectKind::ExpectedValueMismatch,
                        coord: key.clone(),
                        detail: format!(
                            "expected '{}', observed '{}'",
                            ed.expected_value, ac.display_value
                        ),
                    });
                } else {
                    verified_edits += 1;
                }
            }
            None => {
                defects.push(TableDefect {
                    kind: TableDefectKind::ExpectedValueMismatch,
                    coord: key.clone(),
                    detail: "edited cell missing from post-edit snapshot".into(),
                });
            }
        }
    }

    let mut preserved_formulas = 0usize;
    let mut all_coords: HashSet<String> = before_map
        .keys()
        .chain(after_map.keys())
        .cloned()
        .collect();
    for key in all_coords.drain() {
        let bc = before_map.get(&key).copied();
        let ac = after_map.get(&key).copied();

        if let Some(a) = ac {
            let was_error = bc.is_some_and(|b| is_formula_error(&b.display_value));
            if is_formula_error(&a.display_value) && !was_error && !edit_coords.contains(&key) {
                defects.push(TableDefect {
                    kind: TableDefectKind::FormulaErrorIntroduced,
                    coord: key.clone(),
                    detail: format!("downstream formula error {}", a.display_value.trim()),
                });
            }
        }

        if edit_coords.contains(&key) {
            continue;
        }

        let b_formula = bc
            .and_then(|b| b.formula.as_deref())
            .map(str::trim)
            .filter(|f| f.starts_with('='));
        let a_formula = ac
            .and_then(|a| a.formula.as_deref())
            .map(str::trim)
            .filter(|f| f.starts_with('='));

        if let Some(bf) = b_formula {
            match a_formula {
                Some(af) if af == bf => preserved_formulas += 1,
                _ => defects.push(TableDefect {
                    kind: TableDefectKind::FormulaClobbered,
                    coord: key.clone(),
                    detail: "untargeted formula cell altered or deleted".into(),
                }),
            }
            continue;
        }

        let b_val = bc.map(|b| b.display_value.trim()).unwrap_or("");
        let a_val = ac.map(|a| a.display_value.trim()).unwrap_or("");
        if b_val != a_val {
            defects.push(TableDefect {
                kind: TableDefectKind::UnintendedNeighborMutation,
                coord: key.clone(),
                detail: format!("neighbor changed from '{b_val}' to '{a_val}'"),
            });
        }
    }

    if defects.is_empty() {
        TableVerifyVerdict::Passed {
            verified_edits,
            preserved_formulas,
        }
    } else {
        defects.sort_by(|a, b| a.coord.cmp(&b.coord));
        TableVerifyVerdict::Failed { defects }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(coord: &str, val: &str, formula: Option<&str>) -> CellState {
        CellState {
            coord: coord.into(),
            display_value: val.into(),
            formula: formula.map(str::to_owned),
        }
    }

    #[test]
    fn verifies_valid_edit_accounting_negative_and_catches_all_defect_classes() {
        let before = vec![
            cell("B2", "$1,000.00", None),
            cell("B3", "($150.00)", None),
            cell("B4", "$850.00", Some("=SUM(B2:B3)")),
            cell("C2", "2026-Q4", None),
        ];
        let after_ok = vec![
            cell("B2", "$1,250.00", None),
            cell("B3", "($150.00)", None),
            cell("B4", "$1,100.00", Some("=SUM(B2:B3)")),
            cell("C2", "2026-Q4", None),
        ];
        assert_eq!(
            verify_table_edit(
                &before,
                &after_ok,
                &[
                    ExpectedCellEdit {
                        coord: "b2".into(),
                        expected_value: "1250".into(),
                        allow_formula_overwrite: false,
                    },
                    ExpectedCellEdit {
                        coord: "B3".into(),
                        expected_value: "-150.00".into(),
                        allow_formula_overwrite: false,
                    },
                ],
                0,
                4,
                4,
            ),
            TableVerifyVerdict::Passed {
                verified_edits: 2,
                preserved_formulas: 1,
            }
        );

        let after_bad = vec![
            cell("B2", "$1,250.00", None),
            cell("B3", "($150.00)", None),
            cell("B4", "#REF!", None),
            cell("C2", "CORRUPTED", None),
        ];
        let v = verify_table_edit(
            &before,
            &after_bad,
            &[ExpectedCellEdit {
                coord: "B2".into(),
                expected_value: "1250".into(),
                allow_formula_overwrite: false,
            }],
            0,
            4,
            3,
        );
        match v {
            TableVerifyVerdict::Failed { defects } => {
                assert!(defects.iter().any(|d| d.kind == TableDefectKind::FormulaClobbered));
                assert!(defects
                    .iter()
                    .any(|d| d.kind == TableDefectKind::FormulaErrorIntroduced));
                assert!(defects
                    .iter()
                    .any(|d| d.kind == TableDefectKind::UnintendedNeighborMutation));
                assert!(defects.iter().any(|d| d.kind == TableDefectKind::RowCountDrift));
            }
            other => panic!("expected Failed, got {other:?}"),
        }

        // Sparse deletion of an untargeted formula cell must also fail closed.
        let after_deleted_formula = vec![
            cell("B2", "$1,250.00", None),
            cell("B3", "($150.00)", None),
            cell("C2", "2026-Q4", None),
        ];
        match verify_table_edit(
            &before,
            &after_deleted_formula,
            &[ExpectedCellEdit {
                coord: "B2".into(),
                expected_value: "1250".into(),
                allow_formula_overwrite: false,
            }],
            0,
            4,
            4,
        ) {
            TableVerifyVerdict::Failed { defects } => {
                assert!(defects
                    .iter()
                    .any(|d| d.coord == "B4" && d.kind == TableDefectKind::FormulaClobbered));
            }
            other => panic!("expected sparse deletion failure, got {other:?}"),
        }

        for err in EXCEL_ERRORS {
            assert!(is_formula_error(err), "must flag {err}");
        }
        assert!(!is_formula_error("$1,250.00"));
    }
}
