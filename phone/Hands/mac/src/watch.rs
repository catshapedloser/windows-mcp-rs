//! The phone, live, for a person: a page on this Mac that passes the runner's stream through.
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
    format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\">\
         <title>Phone, live</title><body style=\"margin:0;background:#111;display:grid;place-items:center;height:100vh\">\
         <img src=\"/{secret}/stream\" alt=\"The phone's screen, live\" style=\"max-width:96vw;max-height:96vh;border-radius:24px\">"
    )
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
    } else {
        write!(client, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").ok()?;
    }
    Some(())
}
