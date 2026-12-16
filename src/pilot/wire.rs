//! The shapes every provider translator shares: what the engine sends a tool
//! result as, and how a reply to it looks.

use serde_json::{json, Value};

/// Splits `data:image/png;base64,....` into its type and data.
pub fn picture(url: &str) -> Option<(&str, &str)> {
    url.strip_prefix("data:")?.split_once(";base64,")
}

/// The engine's tool answer, as an MCP tool returns it.
pub fn shown(items: &Value) -> Vec<Value> {
    items
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| match item["type"].as_str()? {
            "inputText" => Some(json!({"type": "text", "text": item["text"]})),
            "inputImage" => picture(item["imageUrl"].as_str()?)
                .map(|(kind, data)| json!({"type": "image", "data": data, "mimeType": kind})),
            _ => None,
        })
        .collect()
}

/// A tool call that was not run, and why.
pub fn refusal(why: &str) -> Value {
    json!({"content": [{"type": "text", "text": why}], "isError": true})
}

/// Models sometimes fence JSON even when asked not to.
pub fn bare(text: &str) -> String {
    let t = text.trim();
    let Some(inside) = t.strip_prefix("```").and_then(|t| t.strip_suffix("```")) else {
        return t.into();
    };
    inside.split_once('\n').map_or(inside, |(_, body)| body).trim().into()
}
