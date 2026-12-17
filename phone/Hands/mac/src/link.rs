//! The runner's small HTTP server. One request per connection.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Link {
    pub host: String,
    pub port: u16,
    pub token: String,
}

impl Link {
    /// Sends a GET and hands back the connection, for a reply that goes on and on.
    pub fn open(&self, path: &str) -> Result<TcpStream, String> {
        self.send("GET", path, b"", Duration::from_secs(20))
    }

    fn send(&self, method: &str, path: &str, body: &[u8], wait: Duration) -> Result<TcpStream, String> {
        let address = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|e| format!("cannot resolve {}: {e}", self.host))?
            .next()
            .ok_or_else(|| format!("no address for {}", self.host))?;
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5))
            .map_err(|e| format!("the runner is not answering at {address}: {e}"))?;
        stream.set_read_timeout(Some(wait)).map_err(|e| e.to_string())?;
        stream.set_nodelay(true).ok();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: phone\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.token,
            body.len()
        );
        let mut out = head.into_bytes();
        out.extend_from_slice(body);
        stream.write_all(&out).map_err(|e| format!("cannot send: {e}"))?;
        Ok(stream)
    }

    /// `wait` is how long the phone may take to answer: a long scroll takes many seconds.
    pub fn request(&self, method: &str, path: &str, body: &[u8], wait: Duration) -> Result<Vec<u8>, String> {
        let mut stream = self.send(method, path, body, wait)?;
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).map_err(|e| format!("no answer: {e}"))?;
        parse(&reply)
    }
}

/// The body of a whole HTTP reply, or why there is none. A cut reply is an error, never a short body.
fn parse(reply: &[u8]) -> Result<Vec<u8>, String> {
    let split = reply
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("the runner closed the connection without answering")?;
    let head = String::from_utf8_lossy(&reply[..split]);
    let body = &reply[split + 4..];
    let length: usize = head
        .lines()
        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse().ok()))
        .ok_or("the reply has no length")?;
    if body.len() < length {
        return Err("the reply was cut off".into());
    }
    let status = head.split_whitespace().nth(1).unwrap_or("");
    if status == "401" {
        return Err("the runner refused the key; run `hands up` again".into());
    }
    Ok(body[..length].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_reply_is_not_a_short_body() {
        assert_eq!(parse(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap(), b"ok");
        assert!(parse(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nok").is_err());
        assert!(parse(b"").is_err());
        assert!(parse(b"HTTP/1.1 401 Error\r\nContent-Length: 2\r\n\r\nno").unwrap_err().contains("refused the key"));
    }
}
