//! High-speed shared web scraper using persistent HTTP/2 + gzip `reqwest::Client`,
//! 30-second in-memory LRU cache, linear-time HTML boilerplate stripping, and query passage ranking.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

const CACHE_TTL: Duration = Duration::from_secs(30);
const CACHE_MAX: usize = 32;
const MAX_BODY_BYTES: usize = 12 * 1024 * 1024;

struct CachedPage {
    title: String,
    markdown: String,
    fetched_at: Instant,
}

static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static CACHE: OnceLock<Mutex<HashMap<String, CachedPage>>> = OnceLock::new();

fn client() -> &'static reqwest::Client {
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(6))
            .timeout(Duration::from_secs(25))
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_nodelay(true)
            .user_agent("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/142.0 Safari/537.36")
            .build()
            .expect("scrape http client")
    })
}

fn cache() -> &'static Mutex<HashMap<String, CachedPage>> {
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Fast linear-time HTML boilerplate stripper: removes <script>, <style>, <noscript>, <svg>,
/// <nav>, <footer>, <aside> blocks, and focuses on <article>/<main> if substantial.
pub(crate) fn clean_html_boilerplate(html: &str) -> (String, String) {
    let lower = html.to_ascii_lowercase();
    let title = lower
        .find("<title")
        .and_then(|s| lower[s..].find('>').map(|g| s + g + 1))
        .and_then(|start| lower[start..].find("</title>").map(|e| html[start..start + e].trim().to_string()))
        .unwrap_or_default();

    let slice = if let Some(m) = lower.find("<main") {
        if let Some(end) = lower[m..].find("</main>") {
            if end > 600 { &html[m..m + end + 7] } else { html }
        } else { html }
    } else if let Some(a) = lower.find("<article") {
        if let Some(end) = lower[a..].find("</article>") {
            if end > 600 { &html[a..a + end + 10] } else { html }
        } else { html }
    } else {
        html
    };

    let bytes = slice.as_bytes();
    let low_slice = slice.to_ascii_lowercase();
    let mut out = String::with_capacity(slice.len());
    let mut i = 0usize;
    let strip_tags = ["script", "style", "noscript", "svg", "nav", "footer", "aside"];
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let mut skipped = false;
            for tag in &strip_tags {
                let open = format!("<{tag}");
                if low_slice[i..].starts_with(&open) {
                    let next_ch = bytes.get(i + open.len()).copied().unwrap_or(b' ');
                    if next_ch == b'>' || next_ch.is_ascii_whitespace() || next_ch == b'/' {
                        let close = format!("</{tag}>");
                        if let Some(end) = low_slice[i..].find(&close) {
                            i += end + close.len();
                            skipped = true;
                            break;
                        }
                    }
                }
            }
            if skipped {
                continue;
            }
        }
        let ch = slice[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    (title, out)
}

/// If a query is given, rank paragraphs by keyword overlap and prepend top matching passages.
fn rank_for_query(md: &str, query: &str) -> String {
    let q_words: Vec<String> = query
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_ascii_lowercase())
        .filter(|w| w.len() >= 3)
        .collect();
    if q_words.is_empty() {
        return md.to_string();
    }
    let paras: Vec<&str> = md.split("\n\n").filter(|p| !p.trim().is_empty()).collect();
    let mut scored: Vec<(usize, &str)> = paras
        .iter()
        .map(|&p| {
            let pl = p.to_ascii_lowercase();
            let hits = q_words.iter().filter(|w| pl.contains(w.as_str())).count();
            (hits, p)
        })
        .filter(|(h, _)| *h > 0)
        .collect();
    if scored.is_empty() {
        return md.to_string();
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    let top: Vec<&str> = scored.into_iter().take(18).map(|(_, p)| p).collect();
    format!("[Top {} passages matching {:?}]\n\n{}", top.len(), query, top.join("\n\n"))
}

pub async fn fetch_url(url_str: &str, a: &Value) -> Result<String, String> {
    let u = url::Url::parse(url_str).map_err(|e| format!("Invalid URL: {e}"))?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err("Only http(s) URLs are supported".into());
    }
    let query = crate::util::arg_str(a, "query").unwrap_or_default();
    let no_cache = crate::util::arg_bool(a, "no_cache", false);
    let key = u.as_str().to_string();

    if !no_cache {
        let mut map = crate::util::lock_or_recover(cache());
        map.retain(|_, v| v.fetched_at.elapsed() < CACHE_TTL);
        if let Some(hit) = map.get(&key) {
            let body = if query.is_empty() { hit.markdown.clone() } else { rank_for_query(&hit.markdown, &query) };
            let body = crate::util::smart_truncate(body.trim(), 55_000);
            let tline = if hit.title.is_empty() { String::new() } else { format!("Title: {}\n", hit.title) };
            let qline = if query.is_empty() { String::new() } else { format!("Query: {query}\n") };
            return Ok(format!("URL: {url_str} [cached]\n{tline}{qline}Content:\n{body}"));
        }
    }

    let t0 = Instant::now();
    let resp = client()
        .get(u.as_str())
        .header(reqwest::header::ACCEPT, "text/html,application/xhtml+xml,application/xml;q=0.9,text/plain;q=0.8,*/*;q=0.5")
        .send()
        .await
        .map_err(|e| format!("HTTP request failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("HTTP request failed: status {status}"));
    }
    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let bytes = resp.bytes().await.map_err(|e| format!("HTTP read failed: {e}"))?;
    if bytes.len() > MAX_BODY_BYTES {
        return Err(format!("Response too large ({} bytes > 12MB cap)", bytes.len()));
    }
    let raw = String::from_utf8_lossy(&bytes);
    let (title, md) = if ct.contains("json") || ct.contains("text/plain") || ct.contains("markdown") {
        (String::new(), raw.into_owned())
    } else {
        let (title, cleaned) = clean_html_boilerplate(&raw);
        let md = html2text::from_read(cleaned.as_bytes(), 120);
        (title, md)
    };
    let ms = t0.elapsed().as_millis();
    {
        let mut map = crate::util::lock_or_recover(cache());
        if map.len() >= CACHE_MAX {
            if let Some(oldest) = map.iter().min_by_key(|(_, v)| v.fetched_at).map(|(k, _)| k.clone()) {
                map.remove(&oldest);
            }
        }
        map.insert(key, CachedPage { title: title.clone(), markdown: md.clone(), fetched_at: Instant::now() });
    }
    let body = if query.is_empty() { md } else { rank_for_query(&md, &query) };
    let body = crate::util::smart_truncate(body.trim(), 55_000);
    let tline = if title.is_empty() { String::new() } else { format!("Title: {title}\n") };
    let qline = if query.is_empty() { String::new() } else { format!("Query: {query}\n") };
    Ok(format!("URL: {url_str} [{ms}ms]\n{tline}{qline}Content:\n{body}"))
}
