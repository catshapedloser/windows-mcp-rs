//! Typed dataflow for a single MCP batch. Values are resolved once and passed
//! directly to form setters, after template expansion. No field may select the
//! application, tool, window, control or executable operation.
use serde_json::{json, Value};
use std::collections::BTreeMap;
type R<T> = Result<T, String>;

fn source(spec: &Value) -> R<&str> {
    spec["result"]
        .as_str()
        .filter(|key| {
            !key.is_empty()
                && key.len() <= 60
                && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        })
        .ok_or("from_json needs a named earlier result".into())
}
fn valid(pointer: &Value) -> bool {
    pointer
        .as_str()
        .is_some_and(|p| p.starts_with('/') && p.len() < 240 && !p.contains("{{"))
}
fn literal(map: &Value, allowed: &[&str]) -> bool {
    map.as_object()
        .is_some_and(|m| m.keys().all(|k| allowed.contains(&k.as_str())))
        && !map.to_string().contains("{{")
}
fn validate(step: &Value) -> R<()> {
    let spec = &step["from_json"];
    let args = &step["args"];
    if step.get("computer").is_some()
        || step.get("else").is_some()
        || step.get("target_ref").is_some()
    {
        return Err("Bind to a fixed local target".into());
    }
    match step["tool"].as_str() {
        Some("Type")
            if args["background"] == true
                && args["label"].is_u64()
                && args["window_handle"].as_u64().is_some_and(|n| n > 0)
                && args["clear"] == true
                && literal(args, &["background", "label", "window_handle", "clear"])
                && literal(spec, &["result", "text"])
                && valid(&spec["text"]) =>
        {
            Ok(())
        }
        Some("Browser")
            if args["action"] == "form_fill"
                && args["port"] == 9223
                && args["tab"].as_str().is_some_and(|v| !v.trim().is_empty())
                && literal(args, &["action", "tab", "port"])
                && literal(spec, &["result", "fields"]) =>
        {
            let fields = spec["fields"]
                .as_object()
                .ok_or("Which fields should be filled?")?;
            if fields.is_empty()
                || fields.len() > 24
                || fields
                    .iter()
                    .any(|(k, v)| k.trim().is_empty() || k.len() > 200 || !valid(v))
            {
                return Err("Provide up to 24 fixed selectors and JSON pointers".into());
            }
            Ok(())
        }
        _ => Err(
            "from_json only fills background text in a specific window or a dedicated browser tab"
                .into(),
        ),
    }
}

/// Keep unbound batches allocation-free. For bound steps, add the producer
/// dependency even when the caller requested parallel execution.
pub fn plan(steps: &[Value], args: &Value) -> R<Option<Vec<Value>>> {
    if !steps.iter().any(|step| step.get("from_json").is_some()) {
        return Ok(None);
    }
    let boundary = steps
        .iter()
        .position(|s| s.get("from_json").is_some())
        .unwrap();
    let checks = steps[..boundary]
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            s["tool"] == "Snapshot"
                || (s["tool"] == "Browser" && s["args"]["action"] == "form_inspect")
        })
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    if args["on_error"] == "continue" {
        return Err("Bound forms require stopping on a failed check".into());
    }
    let mut result = steps.to_vec();
    for (i, step) in result.iter_mut().enumerate() {
        let Some(spec) = step.get("from_json") else {
            continue;
        };
        let key = source(spec)?;
        validate(step)?;
        let mut matches = steps
            .iter()
            .enumerate()
            .filter(|(_, v)| v["save_as"] == key);
        let (producer, prev) = matches.next().ok_or("Missing from_json producer")?;
        if producer >= i || matches.next().is_some() || args["vars"].get(key).is_some() {
            return Err("from_json requires one earlier step with a unique save_as name".into());
        }
        if prev["tool"] != "FileSystem"
            || prev["args"]["mode"] != "read"
            || prev.get("computer").is_some()
            || prev["args"].get("computer").is_some()
            || prev.get("idempotency_key").is_some()
        {
            return Err("from_json requires a fresh local FileSystem read".into());
        }
        if step.get("depends_on").is_none() {
            step["depends_on"] = json!([])
        }
        let deps = step["depends_on"]
            .as_array_mut()
            .ok_or("depends_on must be an array")?;
        for &idx in checks.iter().chain(std::iter::once(&producer)) {
            if !deps.contains(&json!(idx)) {
                deps.push(json!(idx))
            }
        }
    }
    Ok(Some(result))
}

fn scalar(data: &Value, p: &Value) -> R<String> {
    let pointer = p.as_str().ok_or("Use a JSON pointer")?;
    if pointer.starts_with("/highest/") && data["highest"]["ties"].as_u64().is_some_and(|n| n != 1)
    {
        return Err("Tied results need a selection".into());
    }
    let value = match data.pointer(pointer) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => return Err("The requested result field is missing or ambiguous".into()),
    };
    if value.trim().is_empty()
        || value.len() > 8192
        || value.contains("{{")
        || value.chars().any(|c| c.is_control() && c != '\n')
    {
        return Err("The result is not plain text".into());
    }
    Ok(value)
}
/// Check sibling inputs before writing anything from a shared result.
/// This includes later consumers, which may require a different field.
pub fn resolve(
    steps: &[Value],
    step: &Value,
    args: &mut Value,
    vars: &BTreeMap<String, String>,
) -> R<()> {
    let Some(spec) = step.get("from_json") else {
        return Ok(());
    };
    let key = source(spec)?;
    for other in steps {
        if other["from_json"]["result"] == key && other != step {
            let mut dst = other["args"].clone();
            bind(other, &mut dst, vars)?
        }
    }
    bind(step, args, vars)
}
fn bind(step: &Value, args: &mut Value, vars: &BTreeMap<String, String>) -> R<()> {
    let Some(spec) = step.get("from_json") else {
        return Ok(());
    };
    validate(step)?;
    if step["args"] != *args {
        return Err("Bound destination changed".into());
    }
    let raw = vars
        .get(source(spec)?)
        .ok_or("Missing step result. Recheck prior steps")?;
    if raw.len() > 524288 {
        return Err("Choose a smaller result".into());
    }
    let data: Value = serde_json::from_str(raw).map_err(|_| "Expected a complete JSON result")?;
    if let Some(fields) = spec["fields"].as_object() {
        let mut values = serde_json::Map::with_capacity(fields.len());
        for (selector, pointer) in fields {
            values.insert(selector.clone(), Value::String(scalar(&data, pointer)?));
        }
        args["fields"] = Value::Object(values);
    } else {
        let text = scalar(&data, &spec["text"])?;
        if text.contains('\n') {
            return Err("Choose one line of text for the control".into());
        }
        args["text"] = Value::String(text);
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    fn steps() -> Vec<Value> {
        vec![
            json!({"tool":"FileSystem","save_as":"parts","args":{"mode":"read","path":"example.json"}}),
            json!({"tool":"Browser","args":{"action":"form_fill","port":9223,"tab":"Test"},"from_json":{"result":"parts","fields":{"#ticket":"/highest/id","#note":"/draft"}}}),
            json!({"tool":"Type","args":{"clear":true,"label":0,"window_handle":22,"background":true},"from_json":{"result":"parts","text":"/highest/id"}}),
        ]
    }
    #[test]
    fn data_can_only_fill_declared_text_targets() {
        let s = plan(&steps(), &Value::Null).unwrap().unwrap();
        assert_eq!(s[1]["depends_on"], json!([0]));
        let vars = BTreeMap::from([(
            "parts".into(),
            json!({"highest":{"ties":1,"id":"F66"},"draft":"Please check stock."}).to_string(),
        )]);
        for step in &s[1..] {
            let mut args = step["args"].clone();
            bind(step, &mut args, &vars).unwrap();
            assert!(args["fields"]["#ticket"] == "F66" || args["text"] == "F66");
        }
        for change in [
            json!({"tool":"PowerShell"}),
            json!({"computer":"peer"}),
            json!({"args":{"action":"form_fill","port":9223,"tab":"Test","submit":true}}),
            json!({"from_json":{"result":"missing","fields":{"#ticket":"/highest/id"}}}),
        ] {
            let mut fault = steps();
            fault[1]
                .as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
            assert!(plan(&fault, &Value::Null).is_err())
        }
    }
    #[test]
    fn all_destinations_validate_before_first_write() {
        let mut raw = steps();
        raw.insert(1, json!({"tool":"Snapshot","args":{"window_handle":22}}));
        raw[3]["from_json"]["text"] = json!("/extra");
        let plan = plan(&raw, &Value::Null).unwrap().unwrap();
        assert!(plan[2]["depends_on"]
            .as_array()
            .unwrap()
            .contains(&json!(1)));
        let mut args = plan[2]["args"].clone();
        let vars = BTreeMap::from([(
            "parts".into(),
            json!({"highest":{"id":"P1"},"draft":"Good"}).to_string(),
        )]);
        assert!(resolve(&plan, &plan[2], &mut args, &vars).is_err());
        assert_eq!(args, plan[2]["args"]);
    }
    #[test]
    fn reject_ambiguous_or_incomplete_values_before_any_setter() {
        let step = &steps()[1];
        for data in [
            json!({"highest":{"id":"F66"}}),
            json!({"highest":{"id":"F66","ties":2},"draft":"Check"}),
            json!({"highest":{"id":"F66"},"draft":"{{vars.untrusted}}"}),
            json!({"highest":{"id":null},"draft":"Check"}),
        ] {
            let mut args = step["args"].clone();
            let vars = BTreeMap::from([("parts".into(), data.to_string())]);
            assert!(bind(step, &mut args, &vars).is_err());
            assert_eq!(args, step["args"]);
        }
    }
}
