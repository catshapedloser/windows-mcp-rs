//! Tiered Micro-Agent Escalator & Parallel Swarm Runner.
//! - Tier 0: deterministic local extract/transform (0ms, free)
//! - Tier 1: fast model (local Ollama if configured, or Gemini Flash)
//! - Tier 2: strong reasoning model (Gemini Pro), auto-escalated when Tier 1 signals
//!   low confidence or `ESCALATE:` prefix, or when `tier="high"` is explicitly requested.
//! - Swarm: runs up to 8 micro-agent prompts concurrently via tokio::task::JoinSet.

use crate::AppState;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn fast_model(st: &AppState) -> String {
    st.cfg.gemini_model.clone()
}

fn high_model(st: &AppState) -> String {
    st.cfg
        .raw
        .get("rust")
        .and_then(|r| r.get("high_model"))
        .and_then(|v| v.as_str())
        .map(String::from)
        .unwrap_or_else(|| "gemini-2.5-pro".to_string())
}

fn ollama_url(st: &AppState) -> Option<(String, String)> {
    let rust = st.cfg.raw.get("rust")?;
    let model = rust.get("local_model").and_then(|v| v.as_str())?;
    if model.trim().is_empty() {
        return None;
    }
    let url = rust
        .get("ollama_url")
        .and_then(|v| v.as_str())
        .unwrap_or("http://127.0.0.1:11434")
        .trim_end_matches('/')
        .to_string();
    Some((url, model.to_string()))
}

async fn call_gemini(api_key: &str, model: &str, prompt: &str, timeout_secs: u64) -> Result<String, String> {
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={api_key}"
    );
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.clamp(5, 120)))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let body = json!({
        "contents": [{ "parts": [{ "text": prompt }] }]
    });
    let resp = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("gemini request ({model}): {e}"))?;
    let status = resp.status();
    let v: Value = resp.json().await.map_err(|e| format!("gemini json ({model}): {e}"))?;
    if !status.is_success() {
        let msg = v["error"]["message"].as_str().unwrap_or("api error");
        return Err(format!("gemini HTTP {status} ({model}): {msg}"));
    }
    let text = v["candidates"][0]["content"]["parts"][0]["text"]
        .as_str()
        .ok_or_else(|| format!("gemini ({model}) returned empty text"))?;
    Ok(text.to_string())
}

async fn call_ollama(base_url: &str, model: &str, prompt: &str, timeout_secs: u64) -> Result<String, String> {
    let url = format!("{base_url}/api/generate");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.clamp(5, 120)))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let body = json!({ "model": model, "prompt": prompt, "stream": false });
    let resp = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("ollama request ({model}): {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("ollama HTTP {} ({model})", resp.status()));
    }
    let v: Value = resp.json().await.map_err(|e| format!("ollama json: {e}"))?;
    Ok(v["response"].as_str().unwrap_or("").to_string())
}

/// Tier 0 deterministic local extractor (runs in <1ms, zero API cost).
pub fn try_tier0(prompt: &str, a: &Value) -> Option<String> {
    let extract = a.get("extract").and_then(|v| v.as_str())?;
    let input = a.get("input").and_then(|v| v.as_str()).unwrap_or(prompt);
    match extract {
        "lines_count" => Some(format!("{}", input.lines().count())),
        "json_keys" => serde_json::from_str::<Value>(input)
            .ok()
            .and_then(|v| v.as_object().map(|m| m.keys().cloned().collect::<Vec<_>>().join(", "))),
        "non_empty_lines" => Some(
            input
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    }
}

pub async fn run_escalate(st: &Arc<AppState>, a: &Value) -> Result<String, String> {
    let t0 = Instant::now();
    let prompt = a
        .get("prompt")
        .or_else(|| a.get("value"))
        .and_then(|v| v.as_str())
        .ok_or("escalate requires 'prompt' (or 'value')")?;
    let tier = a.get("tier").and_then(|v| v.as_str()).unwrap_or("auto");
    let timeout_secs = a.get("timeout").and_then(|v| v.as_u64()).unwrap_or(45);

    // Tier 0 deterministic fast path
    if let Some(out) = try_tier0(prompt, a) {
        return Ok(format!("[tier=0 model=deterministic elapsed={}ms]\n{out}", t0.elapsed().as_millis()));
    }

    let api_key = st
        .cfg
        .gemini_api_key
        .as_deref()
        .filter(|k| !k.trim().is_empty());

    match tier {
        "high" | "pro" | "tier2" => {
            let key = api_key.ok_or("escalate tier=high requires [rust] gemini_api_key in config.toml")?;
            let model = high_model(st);
            let out = call_gemini(key, &model, prompt, timeout_secs).await?;
            Ok(format!("[tier=2 model={model} elapsed={}ms]\n{out}", t0.elapsed().as_millis()))
        }
        "fast" | "local" | "tier1" => {
            if let Some((base, model)) = ollama_url(st) {
                if let Ok(out) = call_ollama(&base, &model, prompt, timeout_secs).await {
                    return Ok(format!("[tier=1 model=ollama:{model} elapsed={}ms]\n{out}", t0.elapsed().as_millis()));
                }
            }
            let key = api_key.ok_or("escalate tier=fast requires [rust] local_model (Ollama) or gemini_api_key in config.toml")?;
            let model = fast_model(st);
            let out = call_gemini(key, &model, prompt, timeout_secs).await?;
            Ok(format!("[tier=1 model={model} elapsed={}ms]\n{out}", t0.elapsed().as_millis()))
        }
        _ => {
            // Auto tier: try Tier 1 with escalation trigger; promote to Tier 2 on ESCALATE: or error
            let wrapped = format!(
                "Answer concisely. If this task requires deep multi-step reasoning, complex debugging, or you are unsure, reply starting with exactly 'ESCALATE:' followed by why.\n\nTask:\n{prompt}"
            );
            let tier1_res = if let Some((base, model)) = ollama_url(st) {
                call_ollama(&base, &model, &wrapped, timeout_secs)
                    .await
                    .map(|o| (format!("ollama:{model}"), o))
            } else if let Some(key) = api_key {
                let model = fast_model(st);
                call_gemini(key, &model, &wrapped, timeout_secs)
                    .await
                    .map(|o| (model, o))
            } else {
                return Err("escalate requires [rust] local_model (Ollama) or gemini_api_key in config.toml (or 'extract' for Tier 0)".into());
            };

            match tier1_res {
                Ok((m, out)) if !out.trim_start().starts_with("ESCALATE:") => {
                    Ok(format!("[tier=1 model={m} escalated=false elapsed={}ms]\n{out}", t0.elapsed().as_millis()))
                }
                _ => {
                    let key = api_key.ok_or("Tier 1 requested escalation to Tier 2, but [rust] gemini_api_key is not set")?;
                    let model = high_model(st);
                    let out = call_gemini(key, &model, prompt, timeout_secs).await?;
                    Ok(format!("[tier=2 model={model} escalated=true elapsed={}ms]\n{out}", t0.elapsed().as_millis()))
                }
            }
        }
    }
}

/// Run multiple micro-agent prompts concurrently (bounded concurrency = 8).
pub async fn run_swarm(st: &Arc<AppState>, a: &Value) -> Result<String, String> {
    let t0 = Instant::now();
    let tasks = a
        .get("tasks")
        .and_then(|v| v.as_array())
        .ok_or("swarm requires 'tasks' array of {id?, prompt, tier?, extract?, input?}")?;
    if tasks.is_empty() {
        return Err("swarm 'tasks' array is empty".into());
    }
    let sem = Arc::new(tokio::sync::Semaphore::new(8));
    let mut set = tokio::task::JoinSet::new();
    for (idx, task) in tasks.iter().enumerate() {
        let st_c = st.clone();
        let task_c = task.clone();
        let sem_c = sem.clone();
        let id = task
            .get("id")
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or_else(|| format!("task_{}", idx + 1));
        set.spawn(async move {
            let _permit = sem_c.acquire().await.ok();
            let res = run_escalate(&st_c, &task_c).await;
            (idx, id, res)
        });
    }

    let mut results = Vec::with_capacity(tasks.len());
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok(item) => results.push(item),
            Err(e) => results.push((usize::MAX, "join_err".into(), Err(format!("task panic: {e}")))),
        }
    }
    results.sort_by_key(|r| r.0);

    let ok_count = results.iter().filter(|r| r.2.is_ok()).count();
    let mut out = vec![format!(
        "Swarm complete: {ok_count}/{} succeeded in {}ms",
        results.len(),
        t0.elapsed().as_millis()
    )];
    for (_, id, res) in results {
        match res {
            Ok(txt) => out.push(format!("[{id}] OK: {txt}")),
            Err(err) => out.push(format!("[{id}] ERR: {err}")),
        }
    }
    Ok(out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tier0_deterministic_extract() {
        let a = json!({"extract": "lines_count", "input": "a\nb\nc\n"});
        assert_eq!(try_tier0("", &a).as_deref(), Some("3"));
        let b = json!({"extract": "json_keys", "input": "{\"alpha\":1,\"beta\":2}"});
        assert_eq!(try_tier0("", &b).as_deref(), Some("alpha, beta"));
    }
}
