//! Small, measured cold-start comparison (Dec 15 single-vendor sample; not cross-vendor).
//! Independent matched questions, not user ratings. Apply to numeric, one-answer table questions only.
use super::{median, supported, History, Pick, Preference, Priority};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

struct Sample {
    id: String,
    first: i64,
    end: i64,
    count: usize,
}
fn measured() -> &'static [Sample] {
    static RESULTS: OnceLock<Vec<Sample>> = OnceLock::new();
    RESULTS.get_or_init(|| {
        let suite: Value =
            serde_json::from_str(include_str!("../../resources/pilot/short-tables.json"))
                .expect("valid Pilot table test data");
        let mut map: BTreeMap<&str, BTreeMap<u64, (i64, i64)>> = BTreeMap::new();
        for r in suite["rows"].as_array().into_iter().flatten() {
            if r["effort"] != "low" || r["task"] != "analysis" || r["passed"] != true {
                continue;
            }
            if let (Some(id), Some(pair), Some(a), Some(b)) = (
                r["model"].as_str(),
                r["pair"].as_u64(),
                r["first_ms"].as_i64(),
                r["total_ms"].as_i64(),
            ) {
                if (1..=b).contains(&a) && pair < 5 {
                    map.entry(id).or_default().insert(pair, (a, b));
                }
            }
        }
        map.into_iter()
            .filter_map(|(id, rows)| {
                let count = rows.len();
                if count != 5 {
                    return None;
                }
                let (a, b): (Vec<_>, Vec<_>) = rows.into_values().unzip();
                Some(Sample {
                    id: id.to_owned(),
                    first: median(&a)?,
                    end: median(&b)?,
                    count,
                })
            })
            .collect()
    })
}
fn usable<'a>(models: &'a [Value]) -> impl Iterator<Item = &'static Sample> + 'a {
    measured().iter().filter(|s| {
        models
            .iter()
            .any(|m| m["id"] == s.id && supported(m, "low"))
    })
}
pub(super) fn comparison(models: &[Value]) -> Vec<Value> {
    usable(models).map(|s|json!({"class":"short tables","model":s.id,"effort":"low","checks":s.count,"first_ms":s.first,"duration_ms":s.end})).collect()
}
pub(super) fn best(
    models: &[Value],
    pref: &Preference,
    history: &History,
    base: Pick,
    text: &str,
) -> Pick {
    if !pref.model.is_empty()
        || !pref.effort.is_empty()
        || pref.priority != Priority::Speed
        || base.source != "Fast start"
        || base.class != "analysis"
        || text.len() > 360
        || text.matches('\n').count() > 5
    {
        return base;
    }
    let plain = crate::pilot::normalized(text);
    let words = plain.split_whitespace().collect::<Vec<_>>();
    let has = |keys: &[&str]| words.iter().any(|w| keys.contains(w));
    if !has(&[
        "table", "invoice", "budget", "compare", "stock", "orders", "rows", "totals",
    ]) || !has(&[
        "which",
        "how",
        "what",
        "sum",
        "biggest",
        "largest",
        "highest",
        "smallest",
        "total",
        "compare",
        "amount",
        "difference",
        "lowest",
        "shortage",
    ]) || has(&[
        "steps",
        "explain",
        "draft",
        "write",
        "search",
        "file",
        "screen",
        "window",
        "xlsx",
        "csv",
        "read",
        "open",
        "create",
        "forecast",
        "carefully",
        "debug",
        "plan",
        "model",
        "sheet",
        "excel",
        "summarize",
        "report",
        "why",
        "reason",
        "detail",
        "detailed",
        "formula",
        "code",
    ]) || words
        .iter()
        .filter(|w| w.bytes().any(|c| c.is_ascii_digit()))
        .count()
        < 2
    {
        return base;
    }
    let mut candidates = usable(models).collect::<Vec<_>>();
    if candidates.len() < 2 {
        return base;
    }
    // The local user's experience can veto the sample winner immediately.
    candidates.retain(|s| {
        !history
            .get(&(base.class.into(), s.id.clone(), "low".into()))
            .is_some_and(|a| a.bad > a.good || (a.total > 1 && a.ok * 5 < a.total * 4))
    });
    let Some(best) = candidates
        .into_iter()
        .min_by_key(|s| s.first * 6 + s.end * 4)
    else {
        return base;
    };
    Pick {
        id: best.id.clone(),
        effort: "low".into(),
        source: "Short table checks",
        class: base.class,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::pilot::picker::choose;
    #[test]
    fn real_measurements_are_a_narrow_prior_and_never_replace_pins() {
        let models = vec![
            json!({"id":"gpt-6.3-astra","efforts":["low","high"],"standard":"high","default":true}),
            json!({"id":"gpt-6.2-sol","efforts":["low","high"]}),
        ];
        let mut history = History::new();
        let select = |models: &[Value], history: &History, p: &Preference, text: &str| {
            best(
                models,
                p,
                history,
                choose(models, p, history, "analysis").unwrap(),
                text,
            )
        };
        let auto = Preference::default();
        let q = "Compare the table: 10 units, 22 units. Which is larger?";
        assert_eq!(select(&models, &history, &auto, q).id, "gpt-6.2-sol");
        assert_eq!(select(&models[..1], &history, &auto, q).id, "gpt-6.3-astra");
        for text in [
            "Explain how to compare 2 invoices on 3 pages",
            "Compare this table and write a detailed report on 10 and 20",
            "Analyze the 10 and 20 year forecast",
        ] {
            assert_eq!(select(&models, &history, &auto, text).source, "Fast start");
        }
        for pin in [
            Preference {
                effort: "high".into(),
                ..Default::default()
            },
            Preference {
                model: "gpt-6.3-astra".into(),
                ..Default::default()
            },
        ] {
            assert_eq!(select(&models, &history, &pin, q).source, "Your choice");
        }
        history
            .entry(("analysis".into(), "gpt-6.2-sol".into(), "low".into()))
            .or_default()
            .bad = 1;
        assert_eq!(select(&models, &history, &auto, q).id, "gpt-6.3-astra")
    }
}
