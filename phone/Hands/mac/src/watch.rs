//! The phone, live, for a person: a page on this Mac that passes the runner's stream through
//! and draws over it where fingers land, the way they go, and whatever is being pointed out.
//! The key stays in this program, and the address has a random part so no other page can ask for it.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use crate::link::Link;

pub fn serve(link: &Link, secret: &str) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    println!("Watch the phone at http://127.0.0.1:{port}/{secret}  (Ctrl C to stop)");
    for client in listener.incoming().flatten() {
        let (link, secret) = (link.clone(), secret.to_string());
        std::thread::spawn(move || answer(client, &link, &secret));
    }
    Ok(())
}

fn page(secret: &str) -> String {
    include_str!("watch.html").replace("SECRET", &format!("/{secret}"))
}

fn answer(mut client: TcpStream, link: &Link, secret: &str) -> Option<()> {
    client.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    let mut head = [0u8; 2048];
    let n = client.read(&mut head).ok()?;
    let line = String::from_utf8_lossy(&head[..n]);
    let path = line.split_whitespace().nth(1)?;
    if path == format!("/{secret}") {
        let body = page(secret);
        write!(client, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).ok()?;
    } else if path == format!("/{secret}/stream") {
        let mut phone = link.open("/stream").ok()?;
        // The runner's own reply headers pass through with the pictures.
        std::io::copy(&mut phone, &mut client).ok()?;
    } else if let Some(order) = [("halt", "/halt"), ("resume", "/resume")].iter().find(|(name, _)| {
        line.starts_with("POST ") && path == format!("/{secret}/{name}")
    }) {
        let reply = link.request("POST", order.1, b"", Duration::from_secs(10)).ok()?;
        write!(client, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", reply.len()).ok()?;
        client.write_all(&reply).ok()?;
    } else if let Some(since) = events_since(path, secret) {
        let mut phone = link.open(&format!("/events?since={since}")).ok()?;
        std::io::copy(&mut phone, &mut client).ok()?;
    } else {
        write!(client, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").ok()?;
    }
    Some(())
}

/// The number in `/SECRET/events?since=N`, and only a number: nothing else is passed to the phone.
fn events_since(path: &str, secret: &str) -> Option<u64> {
    path.strip_prefix('/')?.strip_prefix(secret)?.strip_prefix("/events?since=")?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_number_reaches_the_phone() {
        assert_eq!(events_since("/s/events?since=42", "s"), Some(42));
        assert_eq!(events_since("/other/events?since=42", "s"), None);
        assert_eq!(events_since("/s/events?since=1/../act", "s"), None);
    }

    #[test]
    fn the_page_asks_under_its_secret() {
        let page = page("abc");
        assert!(page.contains("src=\"/abc/stream\"") && page.contains("\"/abc/events?since=\""));
        assert!(!page.contains("SECRET"));
    }
}
