//! A deliberately small HTTP/1.1 server. It exists because the OpenSprinkler firmware sends request URLs with
//! raw `"` characters (in the `wto` option), which Node accepts but hyper rejects. Only what this service
//! needs is supported: requests without bodies, and one request per connection.

use crate::app::{self, AppState};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

const MAX_HEAD_BYTES: usize = 16 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Request {
    pub method: String,
    /// The request target exactly as sent: path and query string, not decoded.
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub peer: SocketAddr,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

pub struct Response {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: String,
}

impl Response {
    pub fn new(status: u16, content_type: &'static str, body: String) -> Response {
        Response { status, headers: vec![("Content-Type", content_type.to_string())], body }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Unknown",
    }
}

/// Accepts connections until the listener fails.
pub async fn serve(listener: TcpListener, state: Arc<AppState>) {
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(err) => {
                eprintln!("Unable to accept a connection: {err}");
                continue;
            }
        };
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(err) = connection(stream, peer, state).await {
                // Clients disconnecting early is routine; nothing to report to them either way.
                eprintln!("Connection from {peer} ended with an error: {err}");
            }
        });
    }
}

async fn connection(mut stream: TcpStream, peer: SocketAddr, state: Arc<AppState>) -> std::io::Result<()> {
    let head = match timeout(READ_TIMEOUT, read_head(&mut stream)).await {
        Ok(head) => head?,
        Err(_) => return Ok(()),
    };
    let (response, head_only) = match parse_head(&head, peer) {
        Some(request) => {
            let head_only = request.method == "HEAD";
            (app::dispatch(state, request).await, head_only)
        }
        None => (Response::new(400, "text/plain; charset=utf-8", "Bad Request".to_string()), false),
    };
    write_response(&mut stream, response, head_only).await
}

/// Reads up to and including the blank line that ends the request head.
async fn read_head(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut head = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        head.extend_from_slice(&chunk[..read]);
        if head.windows(4).any(|w| w == b"\r\n\r\n") || head.windows(2).any(|w| w == b"\n\n") {
            return Ok(head);
        }
        if head.len() > MAX_HEAD_BYTES {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "request head too large"));
        }
    }
}

fn parse_head(head: &[u8], peer: SocketAddr) -> Option<Request> {
    let text = std::str::from_utf8(head).ok()?;
    let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    let mut parts = lines.next()?.split(' ');
    let method = parts.next().filter(|m| !m.is_empty())?.to_string();
    let target = parts.next().filter(|t| t.starts_with('/'))?.to_string();
    let version = parts.next()?;
    if !version.starts_with("HTTP/1.") || parts.next().is_some() {
        return None;
    }
    let headers = lines
        .take_while(|l| !l.is_empty())
        .filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())))
        .collect();
    Some(Request { method, target, headers, peer })
}

async fn write_response(stream: &mut TcpStream, response: Response, head_only: bool) -> std::io::Result<()> {
    let mut out = format!("HTTP/1.1 {} {}\r\n", response.status, reason(response.status));
    for (name, value) in &response.headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str(&format!(
        "Date: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S GMT"),
        response.body.len()
    ));
    if !head_only {
        out.push_str(&response.body);
    }
    stream.write_all(out.as_bytes()).await?;
    stream.shutdown().await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> SocketAddr {
        "127.0.0.1:1".parse().unwrap()
    }

    #[test]
    fn parses_raw_quotes_and_headers() {
        let head = b"GET /3?loc=1,2&wto=\"baseETo\":0.2 HTTP/1.1\r\nHost: x\r\nX-Forwarded-For:  1.2.3.4 \r\n\r\n";
        let request = parse_head(head, peer()).unwrap();
        assert_eq!(request.method, "GET");
        assert_eq!(request.target, "/3?loc=1,2&wto=\"baseETo\":0.2");
        assert_eq!(request.header("x-forwarded-for"), Some("1.2.3.4"));
    }

    #[test]
    fn rejects_malformed_request_lines() {
        for head in ["", "GET\r\n\r\n", "GET /a\r\n\r\n", "GET a HTTP/1.1\r\n\r\n", "GET /a SPDY/3\r\n\r\n", "GET /a b HTTP/1.1\r\n\r\n"] {
            assert!(parse_head(head.as_bytes(), peer()).is_none(), "{head:?}");
        }
    }
}
