//! High-speed shared web scraper using a single static HTTP/2 + gzip/brotli `reqwest::Client`,
//! 5-second in-memory LRU cache keyed by URL + params, single-pass zero-regex HTML boilerplate
//! stripping, and query passage ranking.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

const CACHE_TTL: Duration = Duration::from_secs(5);
const CACHE_MAX: usize = 64;
const MAX_BODY_BYTES: usize = 12 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    url: String,
    query: String,
    use_sampling: bool,
}

struct CachedEntry {
    response: String,
    fetched_at: Instant,
    last_used: u64,
}

struct LruCache {
    entries: HashMap<CacheKey, CachedEntry>,
    clock: u64,
    ttl: Duration,
    max_entries: usize,
}

impl LruCache {
    fn new(ttl: Duration, max_entries: usize) -> Self {
        Self {
            entries: HashMap::with_capacity(max_entries),
            clock: 0,
            ttl,
            max_entries,
        }
    }

    fn get(&mut self, key: &CacheKey) -> Option<String> {
        let expired = match self.entries.get(key) {
            Some(entry) => entry.fetched_at.elapsed() >= self.ttl,
            None => return None,
        };
        if expired {
            self.entries.remove(key);
            return None;
        }
        self.clock = self.clock.wrapping_add(1);
        let clock = self.clock;
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_used = clock;
            return Some(entry.response.clone());
        }
        None
    }

    fn insert(&mut self, key: CacheKey, response: String) {
        if self.entries.len() >= self.max_entries && !self.entries.contains_key(&key) {
            let ttl = self.ttl;
            self.entries.retain(|_, v| v.fetched_at.elapsed() < ttl);
            if self.entries.len() >= self.max_entries {
                if let Some(lru_key) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, v)| v.last_used)
                    .map(|(k, _)| k.clone())
                {
                    self.entries.remove(&lru_key);
                }
            }
        }
        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(
            key,
            CachedEntry {
                response,
                fetched_at: Instant::now(),
                last_used: self.clock,
            },
        );
    }
}

static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static CACHE: OnceLock<Mutex<LruCache>> = OnceLock::new();

fn client() -> &'static reqwest::Client {
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(6))
            .timeout(Duration::from_secs(25))
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(16)
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(60))
            .http2_adaptive_window(true)
            .gzip(true)
            .brotli(true)
            .user_agent("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/142.0 Safari/537.36")
            .build()
            .expect("scrape http client")
    })
}

fn cache() -> &'static Mutex<LruCache> {
    CACHE.get_or_init(|| Mutex::new(LruCache::new(CACHE_TTL, CACHE_MAX)))
}

/// Zero-allocation ASCII case-insensitive search for a tag starting with `<`.
/// `needle_lower` must be pure ASCII lowercase and begin with `b'<'`.
#[inline]
fn find_tag_ci(haystack: &[u8], needle_lower: &[u8]) -> Option<usize> {
    let n = needle_lower.len();
    if n == 0 || haystack.len() < n {
        return None;
    }
    let rest = &needle_lower[1..];
    let mut pos = 0;
    while pos + n <= haystack.len() {
        let rel = haystack[pos..].iter().position(|&b| b == b'<')?;
        let idx = pos + rel;
        if idx + n > haystack.len() {
            return None;
        }
        if haystack[idx + 1..idx + n].eq_ignore_ascii_case(rest) {
            return Some(idx);
        }
        pos = idx + 1;
    }
    None
}

/// Zero-allocation ASCII case-insensitive search for an opening tag with a valid tag boundary
/// (`>`, `/`, or ASCII whitespace) immediately following the tag name.
#[inline]
fn find_open_tag_ci(haystack: &[u8], open_lower: &[u8]) -> Option<usize> {
    let n = open_lower.len();
    let mut pos = 0;
    while pos + n <= haystack.len() {
        let rel = find_tag_ci(&haystack[pos..], open_lower)?;
        let idx = pos + rel;
        let next = haystack.get(idx + n).copied().unwrap_or(b' ');
        if next == b'>' || next.is_ascii_whitespace() || next == b'/' {
            return Some(idx);
        }
        pos = idx + 1;
    }
    None
}

/// Find `-->` closing an HTML comment, returning the byte offset immediately after `-->`.
#[inline]
fn find_comment_end(haystack: &[u8]) -> Option<usize> {
    let mut pos = 0;
    while pos + 3 <= haystack.len() {
        let rel = haystack[pos..].iter().position(|&b| b == b'-')?;
        let idx = pos + rel;
        if idx + 3 > haystack.len() {
            return None;
        }
        if haystack[idx + 1] == b'-' && haystack[idx + 2] == b'>' {
            return Some(idx + 3);
        }
        pos = idx + 1;
    }
    None
}

/// Fast single-pass, zero-regex HTML boilerplate stripper: removes `<script>`, `<style>`,
/// `<svg>`, `<noscript>`, `<nav>`, `<footer>`, `<aside>`, and HTML comments (`<!-- ... -->`)
/// early via byte-level scanning with 1-byte tag dispatch, and focuses on `<main>`/`<article>`
/// when substantial.
pub(crate) fn clean_html_boilerplate(html: &str) -> (String, String) {
    let all_bytes = html.as_bytes();

    let title = find_open_tag_ci(all_bytes, b"<title")
        .and_then(|s| {
            all_bytes[s..]
                .iter()
                .position(|&b| b == b'>')
                .map(|g| s + g + 1)
        })
        .and_then(|start| {
            find_tag_ci(&all_bytes[start..], b"</title>")
                .map(|e| html[start..start + e].trim().to_string())
        })
        .unwrap_or_default();

    let slice = if let Some(m) = find_open_tag_ci(all_bytes, b"<main") {
        if let Some(end) = find_tag_ci(&all_bytes[m..], b"</main>") {
            if end > 600 { &html[m..m + end + 7] } else { html }
        } else {
            html
        }
    } else if let Some(a) = find_open_tag_ci(all_bytes, b"<article") {
        if let Some(end) = find_tag_ci(&all_bytes[a..], b"</article>") {
            if end > 600 { &html[a..a + end + 10] } else { html }
        } else {
            html
        }
    } else {
        html
    };

    let bytes = slice.as_bytes();
    let mut out = String::with_capacity(slice.len());
    let mut copy_start = 0usize;
    let mut pos = 0usize;

    while pos < bytes.len() {
        let Some(rel) = bytes[pos..].iter().position(|&b| b == b'<') else {
            break;
        };
        let idx = pos + rel;
        let Some(&first) = bytes.get(idx + 1) else {
            break;
        };

        let matched: Option<(usize, &[u8])> = match first.to_ascii_lowercase() {
            b's' => {
                if bytes[idx + 1..].len() >= 6 && bytes[idx + 1..idx + 7].eq_ignore_ascii_case(b"script") {
                    Some((6, b"</script>"))
                } else if bytes[idx + 1..].len() >= 5 && bytes[idx + 1..idx + 6].eq_ignore_ascii_case(b"style") {
                    Some((5, b"</style>"))
                } else if bytes[idx + 1..].len() >= 3 && bytes[idx + 1..idx + 4].eq_ignore_ascii_case(b"svg") {
                    Some((3, b"</svg>"))
                } else {
                    None
                }
            }
            b'n' => {
                if bytes[idx + 1..].len() >= 8 && bytes[idx + 1..idx + 9].eq_ignore_ascii_case(b"noscript") {
                    Some((8, b"</noscript>"))
                } else if bytes[idx + 1..].len() >= 3 && bytes[idx + 1..idx + 4].eq_ignore_ascii_case(b"nav") {
                    Some((3, b"</nav>"))
                } else {
                    None
                }
            }
            b'f' => {
                if bytes[idx + 1..].len() >= 6 && bytes[idx + 1..idx + 7].eq_ignore_ascii_case(b"footer") {
                    Some((6, b"</footer>"))
                } else {
                    None
                }
            }
            b'a' => {
                if bytes[idx + 1..].len() >= 5 && bytes[idx + 1..idx + 6].eq_ignore_ascii_case(b"aside") {
                    Some((5, b"</aside>"))
                } else {
                    None
                }
            }
            b'!' => {
                if bytes[idx..].starts_with(b"<!--") {
                    if let Some(end_rel) = find_comment_end(&bytes[idx + 4..]) {
                        out.push_str(&slice[copy_start..idx]);
                        pos = idx + 4 + end_rel;
                        copy_start = pos;
                        continue;
                    }
                }
                None
            }
            _ => None,
        };

        if let Some((name_len, close_tag)) = matched {
            let after_name = idx + 1 + name_len;
            let next_ch = bytes.get(after_name).copied().unwrap_or(b' ');
            if next_ch == b'>' || next_ch.is_ascii_whitespace() || next_ch == b'/' {
                if let Some(gt_rel) = bytes[after_name..].iter().position(|&b| b == b'>') {
                    let open_end = after_name + gt_rel;
                    if open_end > after_name && bytes[open_end - 1] == b'/' {
                        out.push_str(&slice[copy_start..idx]);
                        pos = open_end + 1;
                        copy_start = pos;
                        continue;
                    }
                    if let Some(close_rel) = find_tag_ci(&bytes[open_end + 1..], close_tag) {
                        out.push_str(&slice[copy_start..idx]);
                        pos = open_end + 1 + close_rel + close_tag.len();
                        copy_start = pos;
                        continue;
                    }
                }
            }
        }

        pos = idx + 1;
    }

    if copy_start < slice.len() {
        out.push_str(&slice[copy_start..]);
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
    let use_sampling = crate::util::arg_bool(a, "use_sampling", true);
    let no_cache = crate::util::arg_bool(a, "no_cache", false);
    let key = CacheKey {
        url: u.as_str().to_string(),
        query: query.clone(),
        use_sampling,
    };

    if !no_cache {
        let mut lru = crate::util::lock_or_recover(cache());
        if let Some(hit) = lru.get(&key) {
            return Ok(hit);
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
    let body = if query.is_empty() { md } else { rank_for_query(&md, &query) };
    let body = crate::util::smart_truncate(body.trim(), 55_000);
    let tline = if title.is_empty() { String::new() } else { format!("Title: {title}\n") };
    let qline = if query.is_empty() { String::new() } else { format!("Query: {query}\n") };
    let tail = format!("{tline}{qline}Content:\n{body}");
    let cached_response = format!("URL: {url_str} [cached]\n{tail}");
    {
        let mut lru = crate::util::lock_or_recover(cache());
        lru.insert(key, cached_response);
    }
    Ok(format!("URL: {url_str} [{ms}ms]\n{tail}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn test_static_client_reused() {
        let c1 = client() as *const reqwest::Client;
        let c2 = client() as *const reqwest::Client;
        assert_eq!(c1, c2, "Scrape must reuse a single static reqwest::Client");
    }

    #[test]
    fn test_lru_cache_eviction_ttl_and_keying() {
        let mut lru = LruCache::new(Duration::from_millis(60), 2);
        let k1 = CacheKey { url: "https://a.test/".into(), query: "".into(), use_sampling: true };
        let k2 = CacheKey { url: "https://a.test/".into(), query: "pricing".into(), use_sampling: true };
        let k3 = CacheKey { url: "https://b.test/".into(), query: "".into(), use_sampling: false };

        lru.insert(k1.clone(), "resp1".into());
        lru.insert(k2.clone(), "resp2".into());
        // Touch k1 so k2 becomes the least-recently-used entry.
        assert_eq!(lru.get(&k1).as_deref(), Some("resp1"));
        lru.insert(k3.clone(), "resp3".into());
        assert_eq!(lru.get(&k1).as_deref(), Some("resp1"), "recently used k1 must remain");
        assert_eq!(lru.get(&k2), None, "least-recently-used k2 must be evicted");
        assert_eq!(lru.get(&k3).as_deref(), Some("resp3"));

        // Verify TTL expiration.
        std::thread::sleep(Duration::from_millis(75));
        assert_eq!(lru.get(&k1), None, "expired entry must not be returned");
    }

    #[test]
    fn test_clean_html_boilerplate_strips_early_and_preserves_utf8() {
        let html = concat!(
            "<!doctype html><html><head>",
            "<TITLE>  Rust &amp; Caf\u{00e9}  </TITLE>",
            "<STYLE type=\"text/css\">.hidden{display:none}</STYLE>",
            "<SCRIPT src=\"app.js\">var x = 1 > 0; alert('bad');</SCRIPT>",
            "</head><body>",
            "<!-- secret comment -->",
            "<nav><a href=\"/\">Home</a></nav>",
            "<svg viewBox=\"0 0 10 10\"><path d=\"M0 0\"/></svg>",
            "<svg class=\"icon\"/>",
            "<aside>Sidebar ad</aside>",
            "<p>Hello Caf\u{00e9} \u{1f680} world</p>",
            "<noscript>Enable JS</noscript>",
            "<footer>Footer text</footer>",
            "</body></html>"
        );
        let (title, cleaned) = clean_html_boilerplate(html);
        assert_eq!(title, "Rust &amp; Caf\u{00e9}");
        assert!(cleaned.contains("Hello Caf\u{00e9} \u{1f680} world"));
        for forbidden in ["display:none", "alert('bad')", "secret comment", "Home", "M0 0", "Sidebar ad", "Enable JS", "Footer text"] {
            assert!(!cleaned.contains(forbidden), "should have stripped {forbidden:?}");
        }
    }

    #[tokio::test]
    async fn test_fetch_url_caches_sub_01ms_and_keys_by_params() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let body = "<html><head><title>Turbo Test</title><style>body{margin:0}</style></head><body><script>console.log(1)</script><svg><rect/></svg><p>Alpha beta gamma paragraph one.</p><p>Rust scrape cache benchmark paragraph two.</p></body></html>";
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&req_buf[..n]).to_ascii_lowercase();
                assert!(req_str.contains("accept-encoding:") && req_str.contains("gzip") && req_str.contains("br"),
                    "client must advertise gzip and br decompression, got: {req_str}");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let url = format!("http://{addr}/page");
        let a_plain = serde_json::json!({"url": url});
        let first = fetch_url(&url, &a_plain).await.unwrap();
        assert!(first.contains("Title: Turbo Test"));
        assert!(first.contains("Alpha beta gamma"));
        assert!(!first.contains("console.log"));

        // Back-to-back cached call must return [cached] in < 0.1ms (100us).
        let t0 = Instant::now();
        let second = fetch_url(&url, &a_plain).await.unwrap();
        let hit_us = t0.elapsed().as_micros();
        assert!(second.contains("[cached]"));
        assert!(second.contains("Title: Turbo Test"));
        assert!(u128::from(hit_us) < crate::util::one_sample_limit_us(100), "cached fetch took {hit_us}us, expected <100us (<0.1ms)");

        // Different query param must miss the cache and fetch with query ranking.
        let a_query = serde_json::json!({"url": url, "query": "benchmark"});
        let third = fetch_url(&url, &a_query).await.unwrap();
        assert!(!third.contains("[cached]"), "different query param must use a distinct cache key");
        assert!(third.contains("Query: benchmark"));
        assert!(third.contains("benchmark paragraph two"));

        server.await.unwrap();
    }
}
