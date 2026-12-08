//! Just enough HTTP/1.1 for docker's clients: requests with a length or chunked bodies, answers with a length or in
//! chunks, connections kept open between requests, and the hijack that attach and exec use, where the connection turns
//! into a raw stream after the answer's head.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::time::Duration;

use crate::local::UnixStream;

/// Request heads larger than this are refused.
const HEAD_LIMIT: usize = 64 << 10;

pub struct Request {
    pub method: String,
    /// The path without docker's version prefix (`/v1.45`).
    pub path: String,
    pub query: BTreeMap<String, Vec<String>>,
    /// Header names in lower case.
    pub headers: BTreeMap<String, String>,
}

impl Request {
    pub fn param(&self, name: &str) -> Option<&str> {
        self.query.get(name).and_then(|v| v.last()).map(String::as_str)
    }

    pub fn params(&self, name: &str) -> Vec<String> {
        self.query.get(name).cloned().unwrap_or_default()
    }

    /// A query switch as docker writes them: `1`, `true` or `True`.
    pub fn flag(&self, name: &str) -> bool {
        matches!(self.param(name), Some("1" | "true" | "True"))
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    fn chunked(&self) -> bool {
        self.header("transfer-encoding").is_some_and(|t| t.eq_ignore_ascii_case("chunked"))
    }

    fn length(&self) -> usize {
        self.header("content-length").and_then(|l| l.trim().parse().ok()).unwrap_or(0)
    }
}

/// One client connection: requests are read from it, and answers written to it, one after another.
pub struct Connection {
    pub reader: BufReader<UnixStream>,
    pub writer: UnixStream,
    /// Whether an answer to the current request has begun: an error after that cannot be answered any more.
    pub started: bool,
    /// Whether a handler took the current request's body, all or part of it: then what is left of it is unknown.
    body_taken: bool,
}

impl Connection {
    pub fn new(stream: UnixStream) -> Result<Connection> {
        Ok(Connection {
            writer: stream.try_clone()?,
            reader: BufReader::with_capacity(64 << 10, stream),
            started: false,
            body_taken: false,
        })
    }

    /// The next request's head, or `None` when the client closed the connection between requests.
    pub fn next(&mut self) -> Result<Option<Request>> {
        self.started = false;
        self.body_taken = false;
        let mut head = Vec::new();
        loop {
            let mut line = Vec::new();
            let n = self.reader.read_until(b'\n', &mut line)?;
            if n == 0 {
                if head.is_empty() {
                    return Ok(None);
                }
                bail!("the request ended inside its head");
            }
            if (line == b"\r\n" || line == b"\n") && !head.is_empty() {
                break;
            }
            if line == b"\r\n" || line == b"\n" {
                continue;
            }
            head.extend_from_slice(&line);
            if head.len() > HEAD_LIMIT {
                bail!("the request's head is too large");
            }
        }
        let head = String::from_utf8(head).context("the request's head is not text")?;
        let mut lines = head.lines();
        let first = lines.next().context("no request line")?;
        let mut parts = first.split_whitespace();
        let method = parts.next().context("no method")?.to_string();
        let target = parts.next().context("no path")?;
        let mut headers = BTreeMap::new();
        for line in lines {
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
            }
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        Ok(Some(Request { method, path: unversioned(&decode(path)), query: parse_query(query), headers }))
    }

    /// The request's whole body.
    pub fn body(&mut self, request: &Request) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        self.body_reader(request).read_to_end(&mut body)?;
        Ok(body)
    }

    /// Whether a handler took the current request's body.
    pub fn body_taken(&self) -> bool {
        self.body_taken
    }

    /// The request's body as JSON; `null` when there is none.
    pub fn json(&mut self, request: &Request) -> Result<Value> {
        let body = self.body(request)?;
        if body.iter().all(u8::is_ascii_whitespace) {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&body).context("the request's body is not JSON")
    }

    /// The request's body as a stream, ending where the body ends.
    pub fn body_reader<'a>(&'a mut self, request: &Request) -> Box<dyn Read + 'a> {
        self.body_taken = true;
        if request.chunked() {
            Box::new(Chunked { inner: &mut self.reader, left: 0, done: false })
        } else {
            Box::new((&mut self.reader).take(request.length() as u64))
        }
    }

    /// Answers with a body of known length.
    pub fn answer(&mut self, status: u16, content_type: &str, body: &[u8]) -> Result<()> {
        self.started = true;
        write!(
            self.writer,
            "HTTP/1.1 {status} {}\r\nApi-Version: {}\r\nOstype: linux\r\nServer: kulube\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n",
            reason(status),
            super::API_VERSION,
            body.len()
        )?;
        self.writer.write_all(body)?;
        self.writer.flush()?;
        Ok(())
    }

    pub fn json_answer(&mut self, status: u16, value: &Value) -> Result<()> {
        let mut body = serde_json::to_vec(value)?;
        body.push(b'\n');
        self.answer(status, "application/json", &body)
    }

    pub fn empty(&mut self, status: u16) -> Result<()> {
        self.answer(status, "text/plain", b"")
    }

    /// Docker's error body: `{"message": ...}`.
    pub fn error(&mut self, status: u16, message: &str) -> Result<()> {
        self.json_answer(status, &serde_json::json!({ "message": message }))
    }

    /// Whether the client has hung up, waiting up to `wait` to find out. A streamed answer with nothing to send paces
    /// itself with this wait, and stops when no one reads it any more instead of waiting for something to write.
    pub fn hung_up(&mut self, wait: Duration) -> bool {
        if self.reader.get_ref().set_read_timeout(Some(wait)).is_err() {
            std::thread::sleep(wait);
            return false;
        }
        let mut byte = [0u8; 1];
        let gone = matches!(self.reader.read(&mut byte), Ok(0));
        let _ = self.reader.get_ref().set_read_timeout(None);
        gone
    }

    /// Starts an answer whose body comes in chunks, written with `chunk` and ended with `end`.
    pub fn stream(&mut self, status: u16, content_type: &str) -> Result<()> {
        self.started = true;
        write!(
            self.writer,
            "HTTP/1.1 {status} {}\r\nApi-Version: {}\r\nOstype: linux\r\nServer: kulube\r\nContent-Type: {content_type}\r\nTransfer-Encoding: chunked\r\n\r\n",
            reason(status),
            super::API_VERSION
        )?;
        self.writer.flush()?;
        Ok(())
    }

    pub fn chunk(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        write!(self.writer, "{:x}\r\n", bytes.len())?;
        self.writer.write_all(bytes)?;
        self.writer.write_all(b"\r\n")?;
        self.writer.flush()?;
        Ok(())
    }

    pub fn json_chunk(&mut self, value: &Value) -> Result<()> {
        let mut line = serde_json::to_vec(value)?;
        line.push(b'\n');
        self.chunk(&line)
    }

    pub fn end(&mut self) -> Result<()> {
        self.writer.write_all(b"0\r\n\r\n")?;
        self.writer.flush()?;
        Ok(())
    }

    /// Hands the connection over to a raw stream, as attach and exec start do: `101` when the client asked to upgrade,
    /// else `200`, and no body framing after the head.
    pub fn hijack(&mut self, request: &Request, content_type: &str) -> Result<()> {
        self.started = true;
        let upgrade = request.header("upgrade").is_some();
        if upgrade {
            write!(
                self.writer,
                "HTTP/1.1 101 UPGRADED\r\nContent-Type: {content_type}\r\nConnection: Upgrade\r\nUpgrade: tcp\r\nApi-Version: {}\r\n\r\n",
                super::API_VERSION
            )?;
        } else {
            write!(
                self.writer,
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nApi-Version: {}\r\n\r\n",
                super::API_VERSION
            )?;
        }
        self.writer.flush()?;
        Ok(())
    }
}

/// A chunked request body.
struct Chunked<'a> {
    inner: &'a mut BufReader<UnixStream>,
    left: usize,
    done: bool,
}

impl Read for Chunked<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        if self.left == 0 {
            let mut line = String::new();
            self.inner.read_line(&mut line)?;
            if line.trim().is_empty() {
                line.clear();
                self.inner.read_line(&mut line)?;
            }
            let size = line.trim().split(';').next().unwrap_or("0");
            self.left = usize::from_str_radix(size, 16)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "a broken chunk size"))?;
            if self.left == 0 {
                let mut end = String::new();
                self.inner.read_line(&mut end)?;
                self.done = true;
                return Ok(0);
            }
        }
        let want = buf.len().min(self.left);
        let window = buf.get_mut(..want).unwrap_or_default();
        let n = self.inner.read(window)?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "the body ended inside a chunk"));
        }
        self.left -= n;
        if self.left == 0 {
            let mut crlf = [0u8; 2];
            self.inner.read_exact(&mut crlf)?;
        }
        Ok(n)
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        101 => "UPGRADED",
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        304 => "Not Modified",
        400 => "Bad Request",
        404 => "Not Found",
        409 => "Conflict",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        _ => "Unknown",
    }
}

/// `/v1.45/containers/json` → `/containers/json`.
fn unversioned(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/v")
        && let Some(at) = rest.find('/')
        && rest[..at].chars().all(|c| c.is_ascii_digit() || c == '.')
    {
        return rest[at..].to_string();
    }
    path.to_string()
}

fn parse_query(query: &str) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        map.entry(decode(key)).or_default().push(decode(value));
    }
    map
}

/// Percent-decoding, with `+` as a space as forms write it.
pub fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&current) = bytes.get(at) {
        match current {
            b'%' if at + 2 < bytes.len() => {
                let digits = bytes.get(at + 1..at + 3).unwrap_or_default();
                match u8::from_str_radix(std::str::from_utf8(digits).unwrap_or("zz"), 16) {
                    Ok(byte) => {
                        out.push(byte);
                        at += 3;
                        continue;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            byte => out.push(byte),
        }
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_queries_read_as_docker_sends_them() {
        assert_eq!(unversioned("/v1.45/containers/json"), "/containers/json");
        assert_eq!(unversioned("/_ping"), "/_ping");
        assert_eq!(unversioned("/volumes/v1"), "/volumes/v1");
        let query = parse_query("all=1&filters=%7B%22label%22%3A%5B%22a%3Db%22%5D%7D&t=x&t=y");
        assert_eq!(query["filters"], vec![r#"{"label":["a=b"]}"#.to_string()]);
        assert_eq!(query["t"], vec!["x".to_string(), "y".to_string()]);
        assert_eq!(decode("a%2Fb+c%"), "a/b c%");
    }
}
