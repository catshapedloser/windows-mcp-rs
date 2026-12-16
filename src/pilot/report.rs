//! Exact small-table operations. Never infer cents from a model response.
//! Output is plain text or JSON only. Records can never supply selectors or code.
use super::normalized;
use serde_json::{json, Value};
use std::{collections::HashSet, io::Read, path::Path};
type R<T> = Result<T, String>;
const MAX_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub status: String,
    pub query: String,
    pub draft: bool,
}
/// A narrow on-device dictation correction. Never rewrite typed requests,
/// clauses with actions, negations, multiple statuses, or unscoped speech.
/// The resulting request is only handed to the local table reader.
pub fn spoken_total(text: &str) -> Option<String> {
    let subject = text
        .strip_prefix("some of the ")
        .or_else(|| text.strip_prefix("some the "))?;
    let parts: Vec<_> = subject.split_whitespace().collect();
    let (status, rest) = parts.split_first()?;
    let (noun, qualifiers) = rest.split_last()?;
    if !matches!(
        *status,
        "open" | "closed" | "pending" | "unpaid" | "paid" | "overdue" | "approved"
    ) || !matches!(
        *noun,
        "requests" | "invoices" | "tickets" | "expenses" | "orders"
    ) || !matches!(
        qualifiers,
        [] | ["parts"] | ["service"] | ["purchase"] | ["support"] | ["work"]
    ) {
        return None;
    }
    let local = format!("sum the {subject}");
    Request::parse(&local).filter(|r| !r.draft).map(|_| local)
}

impl Request {
    pub fn parse(s: &str) -> Option<Self> {
        let t = super::language::request(s);
        // A local homophone fix is limited to these two read-only phrases.
        let corrected = ["total ", "sum "].iter().find_map(|p| {
            t.strip_prefix(p)?
                .strip_prefix("depending ")
                .map(|suffix| format!("{p}the pending {suffix}"))
        });
        let t = corrected.as_deref().unwrap_or(t);
        if t.split_whitespace().any(|w| {
            matches!(
                w,
                "not"
                    | "don't"
                    | "except"
                    | "excluding"
                    | "without"
                    | "only"
                    | "before"
                    | "after"
                    | "over"
                    | "under"
                    | "between"
            )
        }) {
            return None;
        }
        let has_total = matches!(t.split_whitespace().next(), Some("total" | "sum"))
            || [
                "add up ",
                "how much ",
                "what's the total ",
                "what is the total ",
                "calculate the total ",
                "find the total ",
            ]
            .iter()
            .any(|p| t.starts_with(p))
            || t.contains(" and total ")
            || t.contains(" then total ");
        if !has_total {
            return None;
        }
        let marker = [
            "requests", "orders", "invoices", "expenses", "tickets", "items", "csv",
        ]
        .iter()
        .find_map(|m| t.split_once(m))?;
        let mut statuses = [
            "open", "pending", "unpaid", "closed", "paid", "overdue", "approved", "new",
        ]
        .into_iter()
        .filter(|s| marker.0.split_whitespace().any(|p| p == *s));
        let status = statuses.next()?;
        if statuses.next().is_some() {
            return None;
        }
        let query = marker
            .0
            .split_once(status)?
            .1
            .split_whitespace()
            .filter(|s| {
                !matches!(
                    *s,
                    "the"
                        | "all"
                        | "in"
                        | "on"
                        | "our"
                        | "of"
                        | "my"
                        | "from"
                        | "for"
                        | "a"
                        | "cost"
                        | "amount"
                        | "and"
                        | "to"
                )
            })
            .take(5)
            .collect::<Vec<_>>()
            .join(" ");
        Some(Self {
            status: status.into(),
            query,
            draft: t.contains("reply") || t.contains("draft"),
        })
    }
}

fn parse_cents(input: &str) -> Option<i64> {
    let raw = input.trim();
    let negative = raw.starts_with('-');
    let value = raw
        .strip_prefix('-')
        .unwrap_or(raw)
        .strip_prefix('$')
        .unwrap_or(raw.strip_prefix('-').unwrap_or(raw));
    let (dollars, fraction) = value.split_once('.').unwrap_or((value, ""));
    if dollars.is_empty()
        || !fraction.bytes().all(|b| b.is_ascii_digit())
        || fraction.len() > 2
        || (value.contains('.') && fraction.is_empty())
    {
        return None;
    }
    let mut whole = 0i64;
    for (n, chunk) in dollars.split(',').enumerate() {
        if chunk.is_empty()
            || !chunk.bytes().all(|b| b.is_ascii_digit())
            || n == 0 && dollars.contains(',') && chunk.len() > 3
            || n > 0 && chunk.len() != 3
        {
            return None;
        }
        for b in chunk.bytes() {
            whole = whole.checked_mul(10)?.checked_add((b - b'0') as i64)?;
        }
    }
    let remainder = match fraction.len() {
        0 => 0,
        1 => fraction.parse::<i64>().ok()? * 10,
        _ => fraction.parse::<i64>().ok()?,
    };
    let abs = whole.checked_mul(100)?.checked_add(remainder)?;
    Some(if negative { -abs } else { abs })
}
fn money(cents: i64) -> String {
    let v = cents.unsigned_abs();
    let digits = (v / 100).to_string();
    let mut text = if cents < 0 { "-$" } else { "$" }.to_owned();
    for (n, c) in digits.chars().enumerate() {
        if n > 0 && (digits.len() - n) % 3 == 0 {
            text.push(',')
        }
        text.push(c)
    }
    format!("{text}.{:02}", v % 100)
}
fn compact(s: &str, max: usize) -> R<String> {
    let clean = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() || clean.chars().count() > max || clean.chars().any(char::is_control) {
        return Err("Check the table for empty or oversized values".into());
    }
    Ok(clean)
}
pub fn read(path: &Path, status: &str, draft: bool) -> R<Value> {
    if path.is_symlink() || !path.is_file() {
        return Err("Choose a regular CSV file".into());
    }
    let ext = path
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_lowercase();
    if !matches!(ext.as_str(), "csv" | "tsv") {
        return Err("Select a CSV or TSV table".into());
    }
    let file = std::fs::File::open(path).map_err(|_| "Cannot open table")?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read table")?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("Choose a table under 512 KB".into());
    }
    summarize(
        &bytes,
        if ext == "tsv" { b'\t' } else { b',' },
        status,
        draft,
    )
}
fn summarize(bytes: &[u8], sep: u8, status: &str, draft: bool) -> R<Value> {
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(sep)
        .trim(csv::Trim::All)
        .from_reader(bytes);
    let headers = reader
        .headers()
        .map_err(|_| "Check table headers")?
        .iter()
        .map(normalized)
        .collect::<Vec<_>>();
    let col = |choices: &[&str]| -> R<Option<usize>> {
        let mut found = headers
            .iter()
            .enumerate()
            .filter(|(_, h)| choices.contains(&h.as_str()))
            .map(|(i, _)| i);
        let first = found.next();
        if found.next().is_some() {
            return Err(format!("More than one {} column", choices[0]));
        }
        Ok(first)
    };
    let reference = col(&[
        "id",
        "request",
        "request id",
        "ticket",
        "ticket id",
        "order",
        "invoice",
        "invoice id",
        "order id",
        "reference",
    ])?
    .ok_or("Missing request ID")?;
    let state = col(&["status", "state"])?.ok_or("Missing status")?;
    let name = col(&["item", "description", "title", "part", "subject"])?
        .ok_or("Missing item description")?;
    let currency = col(&["currency", "currency code"])?;
    let team = col(&["team", "department", "assigned team"])?;
    let amount = col(&[
        "amount",
        "total",
        "amount usd",
        "total usd",
        "line total",
        "cost",
        "total cost",
        "extended price",
    ])?;
    let unit = col(&["unit cost", "unit price", "price", "unit cost usd"])?;
    let quantity = col(&["qty", "quantity", "units"])?;
    if amount.is_none() && unit.is_none() {
        return Err("Missing amount or unit price".into());
    }
    if amount.is_none() && quantity.is_none() {
        return Err("Unit price needs a quantity column".into());
    }
    let filter = compact(status, 48)?.to_lowercase();
    let mut refs = HashSet::new();
    let mut total = 0i64;
    let mut top: Option<(i64, String, String, String)> = None;
    let mut count = 0;
    let mut ties = 0;
    for (n, row) in reader.records().enumerate() {
        let line = n + 2;
        let row = row.map_err(|_| format!("Check row {line} for missing fields"))?;
        if row[state].to_lowercase() != filter {
            continue;
        }
        if currency.is_some_and(|c| !row[c].eq_ignore_ascii_case("usd")) {
            return Err(format!("Expected USD in row {line}"));
        }
        let key = compact(&row[reference], 60)?;
        if !refs.insert(key.to_lowercase()) {
            return Err(format!("Duplicate request ID in row {line}"));
        }
        let label = compact(&row[name], 150)?;
        let group = team
            .map(|c| compact(&row[c], 80))
            .transpose()?
            .unwrap_or_default();
        let invalid = || format!("Check amount or quantity in row {line}");
        let extended = match (unit, quantity) {
            (Some(price), Some(q)) => {
                let qty = row[q]
                    .parse::<i64>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(invalid)?;
                Some(
                    parse_cents(&row[price])
                        .and_then(|c| c.checked_mul(qty))
                        .ok_or_else(invalid)?,
                )
            }
            _ => None,
        };
        let value = if let Some(k) = amount {
            let cents = parse_cents(&row[k]).ok_or_else(invalid)?;
            if extended.is_some_and(|v| v != cents) {
                return Err(format!(
                    "Quantity and price disagree with the total in row {line}"
                ));
            }
            cents
        } else {
            extended.ok_or_else(invalid)?
        };
        total = total.checked_add(value).ok_or_else(invalid)?;
        count += 1;
        match top {
            Some((high, ..)) if high > value => (),
            Some((high, ..)) if high == value => ties += 1,
            _ => {
                top = Some((value, key, label, group));
                ties = 1;
            }
        }
    }
    let (highest, id, item, team) = top.ok_or_else(|| format!("No rows with status {filter}"))?;
    let summary = format!(
        "{count} {filter} {} total {}.\nLargest{}  {id}   {item}   {}",
        if count == 1 { "request" } else { "requests" },
        money(total),
        if ties > 1 {
            format!(" ({ties} tied)")
        } else {
            String::new()
        },
        money(highest)
    );
    let note = if draft && ties == 1 {
        Some(format!("I’m checking on {item} for request {id}. Could you confirm availability and the current total of {}?",money(highest)))
    } else {
        None
    };
    let body = match &note {
        Some(msg) => format!("{summary}\n\nUnsent reply\n{msg}"),
        None if draft => format!("{summary}\n\nPick a request before drafting a reply."),
        None => summary.clone(),
    };
    Ok(
        json!({"count":count,"status":filter,"currency":"USD","total_cents":total,"total":money(total),
        "highest":{"id":id,"item":item,"team":team,"cents":highest,"ties":ties},"summary":summary,"draft":note,"body":body}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_money_and_inconsistent_rows() {
        for s in [
            "$1,20.01",
            "$3.001",
            "$-10",
            "$1.2x",
            "42.",
            "=1+2",
            "€1,200.00",
        ] {
            assert_eq!(parse_cents(s), None)
        }
        assert_eq!(parse_cents("$1,240.05"), Some(124005));
        assert_eq!(parse_cents("-$12.8"), Some(-1280));
        let data="Request,Status,Item,Qty,Unit Price,Total\nP10,Open,\"Wheels, red\",2,1.50,3.00\nP11,Open,Tape,1,2.05,2.05\nP12,Closed,Bolt,1,5,5\n";
        let v = summarize(data.as_bytes(), b',', "open", true).unwrap();
        assert_eq!(v["total_cents"], 505);
        assert_eq!(v["highest"]["id"], "P10");
        assert_eq!(v["count"], 2);
        for bad in [
            data.replace("P11", "P10"),
            data.replace("3.00", "3.01"),
            data.replace("Open,Tape,1", "Open,Tape,0"),
        ] {
            assert!(summarize(bad.as_bytes(), b',', "open", false).is_err());
        }
        let tied = summarize(data.replace("2.05", "3.00").as_bytes(), b',', "open", true).unwrap();
        assert!(tied["draft"].is_null());
        assert_eq!(tied["highest"]["ties"], 2);
    }
    #[test]
    fn homophones_are_read_only_and_require_a_whole_utterance() {
        assert_eq!(
            spoken_total("some of the open parts requests").as_deref(),
            Some("sum the open parts requests")
        );
        assert_eq!(
            spoken_total("some the pending support tickets").as_deref(),
            Some("sum the pending support tickets")
        );
        for text in [
            "some invoices",
            "some of the closed files",
            "some of the open tickets look wrong",
            "some of the open and closed invoices",
            "some of the paid invoices then send it",
            "some of the new proposals",
            "delete some of the open tickets",
            "some of the open spoof orders",
        ] {
            assert_eq!(spoken_total(text), None, "{text}");
        }
    }

    #[test]
    fn parse_total_phrase() {
        let req =
            Request::parse("total the open parts requests and draft a reply for the largest one")
                .unwrap();
        assert_eq!(req.query, "parts");
        assert!(req.draft);
        assert_eq!(req.status, "open");
        assert!(Request::parse("total open and pending expenses").is_none());
        assert!(Request::parse("total open expenses over 200").is_none());
        assert_eq!(
            Request::parse("total depending parts requests")
                .unwrap()
                .status,
            "pending"
        );
    }
}
