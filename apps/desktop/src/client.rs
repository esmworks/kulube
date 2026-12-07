//! Docker's Engine API over the local socket `kulube serve` listens on: just the HTTP/1.1 the app needs. Requests ask
//! for the connection to close, answers are read by their length or by their chunks, and a streamed answer (followed
//! logs, events) is read as it comes and ended by shutting the socket down.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::net::UnixStream;

/// The Engine API of one server, reached through its socket.
#[derive(Clone, Debug)]
pub struct Client {
    socket: PathBuf,
}

/// An answer's status and headers, before its body.
struct Head {
    status: u16,
    length: Option<usize>,
    chunked: bool,
    content_type: String,
}

/// A streamed answer: its body, de-chunked, and a way to end it from another thread.
pub struct Stream {
    pub body: Box<dyn Read + Send>,
    /// Whether the body is docker's multiplexed stream (each piece behind an 8-byte header), not raw bytes.
    pub multiplexed: bool,
    closer: Closer,
}

/// Ends a stream from any thread: the reader then sees the end of its body.
#[derive(Clone)]
pub struct Closer {
    #[cfg(unix)]
    stream: std::sync::Arc<UnixStream>,
}

impl Closer {
    pub fn close(&self) {
        #[cfg(unix)]
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

impl Stream {
    pub fn closer(&self) -> Closer {
        self.closer.clone()
    }
}

impl Client {
    pub fn new(socket: impl Into<PathBuf>) -> Client {
        Client { socket: socket.into() }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Whether a server answers on the socket.
    pub fn answers(&self) -> bool {
        self.get("/_ping").is_ok()
    }

    pub fn get(&self, path: &str) -> Result<Value> {
        let (head, body) = self.request("GET", path)?;
        let text = read_body(head.length, head.chunked, body)?;
        if head.status >= 300 {
            bail!(refusal(head.status, &text));
        }
        if head.content_type.starts_with("application/json") {
            Ok(serde_json::from_slice(&text).context("the server's answer is not JSON")?)
        } else {
            Ok(Value::String(String::from_utf8_lossy(&text).into_owned()))
        }
    }

    pub fn post(&self, path: &str) -> Result<()> {
        self.send("POST", path)
    }

    pub fn delete(&self, path: &str) -> Result<()> {
        self.send("DELETE", path)
    }

    /// Asks for an answer that keeps coming, as followed logs and events do.
    pub fn stream(&self, path: &str) -> Result<Stream> {
        let (head, body) = self.request("GET", path)?;
        if head.status >= 300 {
            let text = read_body(head.length, head.chunked, body)?;
            bail!(refusal(head.status, &text));
        }
        let closer = Closer {
            #[cfg(unix)]
            stream: std::sync::Arc::new(body.get_ref().try_clone()?),
        };
        let multiplexed = head.content_type.starts_with("application/vnd.docker.multiplexed-stream");
        let body: Box<dyn Read + Send> = if head.chunked {
            Box::new(Chunked::new(body))
        } else {
            Box::new(body.take(head.length.unwrap_or(usize::MAX) as u64))
        };
        Ok(Stream { body, multiplexed, closer })
    }

    fn send(&self, method: &str, path: &str) -> Result<()> {
        let (head, body) = self.request(method, path)?;
        let text = read_body(head.length, head.chunked, body)?;
        if head.status >= 300 && head.status != 304 {
            bail!(refusal(head.status, &text));
        }
        Ok(())
    }

    #[cfg(unix)]
    fn request(&self, method: &str, path: &str) -> Result<(Head, BufReader<UnixStream>)> {
        let mut stream = UnixStream::connect(&self.socket)
            .with_context(|| format!("no server answers on {}", self.socket.display()))?;
        let length = if method == "GET" { "" } else { "Content-Length: 0\r\n" };
        write!(stream, "{method} {path} HTTP/1.1\r\nHost: kulube\r\nConnection: close\r\n{length}\r\n")?;
        stream.flush()?;
        let mut reader = BufReader::new(stream);
        let head = read_head(&mut reader)?;
        Ok((head, reader))
    }

    #[cfg(not(unix))]
    fn request(&self, _: &str, _: &str) -> Result<(Head, BufReader<std::io::Empty>)> {
        bail!("the desktop app reaches kulube only through a unix socket yet")
    }
}

/// What the server said when it refused: docker's `{"message": ...}`, or the status.
fn refusal(status: u16, body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| format!("the server answered {status}"))
}

fn read_head(reader: &mut impl BufRead) -> Result<Head> {
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .with_context(|| format!("not an HTTP answer: {:?}", line.trim_end()))?;
    let mut head = Head { status, length: None, chunked: false, content_type: String::new() };
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        let Some((name, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "content-length" => head.length = value.parse().ok(),
            "transfer-encoding" => head.chunked = value.eq_ignore_ascii_case("chunked"),
            "content-type" => head.content_type = value.to_ascii_lowercase(),
            _ => {}
        }
    }
    Ok(head)
}

fn read_body(length: Option<usize>, chunked: bool, reader: impl BufRead) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    if chunked {
        Chunked::new(reader).read_to_end(&mut body)?;
    } else if let Some(length) = length {
        reader.take(length as u64).read_to_end(&mut body)?;
    } else {
        reader.take(u64::MAX).read_to_end(&mut body)?;
    }
    Ok(body)
}

/// A chunked body, read as the plain bytes it carries.
struct Chunked<R> {
    reader: R,
    left: usize,
    done: bool,
}

impl<R: BufRead> Chunked<R> {
    fn new(reader: R) -> Self {
        Chunked { reader, left: 0, done: false }
    }
}

impl<R: BufRead> Read for Chunked<R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.done || out.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            let mut line = String::new();
            if self.reader.read_line(&mut line)? == 0 {
                self.done = true;
                return Ok(0);
            }
            let size = line.trim().split(';').next().unwrap_or("");
            self.left = usize::from_str_radix(size, 16)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "a broken chunk size"))?;
            if self.left == 0 {
                self.done = true;
                return Ok(0);
            }
        }
        let wanted = out.len().min(self.left);
        let n = self.reader.read(&mut out[..wanted])?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "the body ended inside a chunk"));
        }
        self.left -= n;
        if self.left == 0 {
            let mut end = String::new();
            self.reader.read_line(&mut end)?;
        }
        Ok(n)
    }
}

/// Which of a container's streams a piece of its output came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Out,
    Err,
}

/// Splits docker's multiplexed stream into its pieces, however the bytes arrive: each piece is a kind byte, three
/// zero bytes, a big-endian length and that many bytes.
#[derive(Default)]
pub struct Demux {
    pending: Vec<u8>,
}

impl Demux {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<(Kind, Vec<u8>)> {
        self.pending.extend_from_slice(bytes);
        let mut pieces = Vec::new();
        loop {
            if self.pending.len() < 8 {
                break;
            }
            let length =
                u32::from_be_bytes([self.pending[4], self.pending[5], self.pending[6], self.pending[7]]) as usize;
            if self.pending.len() < 8 + length {
                break;
            }
            let kind = if self.pending[0] == 2 { Kind::Err } else { Kind::Out };
            pieces.push((kind, self.pending[8..8 + length].to_vec()));
            self.pending.drain(..8 + length);
        }
        pieces
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chunked_body_reads_as_its_bytes() {
        let wire = b"5\r\nhello\r\n7\r\n, world\r\n0\r\n\r\n";
        let mut out = String::new();
        Chunked::new(&wire[..]).read_to_string(&mut out).unwrap();
        assert_eq!(out, "hello, world");
    }

    #[test]
    fn pieces_split_anywhere_come_out_whole() {
        let mut wire = vec![1, 0, 0, 0, 0, 0, 0, 3];
        wire.extend_from_slice(b"out");
        wire.extend_from_slice(&[2, 0, 0, 0, 0, 0, 0, 4]);
        wire.extend_from_slice(b"err\n");
        for cut in 0..wire.len() {
            let mut demux = Demux::default();
            let mut pieces = demux.push(&wire[..cut]);
            pieces.extend(demux.push(&wire[cut..]));
            assert_eq!(pieces, vec![(Kind::Out, b"out".to_vec()), (Kind::Err, b"err\n".to_vec())], "cut at {cut}");
        }
    }

    #[test]
    fn a_refusal_says_the_servers_message() {
        assert_eq!(refusal(404, br#"{"message":"No such container: web"}"#), "No such container: web");
        assert_eq!(refusal(500, b"oops"), "the server answered 500");
    }
}
