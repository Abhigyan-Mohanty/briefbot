//! A small HTTP/1.1 client: one request per connection, streamed answers, and a way to cut one short.
use crate::common::{hold_if_quitting, io_text, Fail, Res};
use crate::llm::Cancel;
use crate::tls::{self, Stream};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::time::Duration;

enum Left {
    Bytes(u64),
    Chunk(u64),
    ToEnd,
    Nothing,
}

pub struct Answer {
    pub status: u16,
    pub reason: String,
    body: BufReader<Stream>,
    left: Left,
}

impl Read for Answer {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Left::Chunk(0) = self.left {
            let mut l = String::new();
            self.body.read_line(&mut l)?;
            if l.trim().is_empty() {
                l.clear(); // the line end after the previous chunk
                self.body.read_line(&mut l)?;
            }
            let n = u64::from_str_radix(l.split(';').next().unwrap_or("").trim(), 16).map_err(|_| io::Error::other("bad chunk"))?;
            self.left = if n == 0 { Left::Nothing } else { Left::Chunk(n) };
        }
        match &mut self.left {
            Left::Nothing | Left::Bytes(0) => Ok(0),
            Left::ToEnd => self.body.read(buf),
            Left::Bytes(n) | Left::Chunk(n) => {
                let most = buf.len().min(*n as usize);
                let got = self.body.read(&mut buf[..most])?;
                if got == 0 && most > 0 {
                    return Err(io::Error::other("the connection closed early"));
                }
                *n -= got as u64;
                Ok(got)
            }
        }
    }
}

impl Answer {
    pub fn text(mut self) -> Res<String> {
        let mut b = vec![];
        self.read_to_end(&mut b)?;
        Ok(String::from_utf8_lossy(&b).into_owned())
    }
}

/// Could not connect ("URLError"); worth another try while a server is starting.
pub const NO_CONNECTION: &str = "URLError";

/// Any status comes back as an answer. With `cancel`, setting it closes the connection.
pub fn request(url: &str, body: Option<&str>, headers: &[(&str, String)], timeout: u64, cancel: Option<&Cancel>) -> Res<Answer> {
    let r = send(url, body, headers, Duration::from_secs(timeout), cancel);
    if let Some(c) = cancel {
        if c.is_set() {
            return Err(Fail::Cancelled);
        }
    }
    if r.is_err() {
        hold_if_quitting();
    }
    r
}

fn send(url: &str, body: Option<&str>, headers: &[(&str, String)], timeout: Duration, cancel: Option<&Cancel>) -> Res<Answer> {
    let (https, rest) = match (url.strip_prefix("http://"), url.strip_prefix("https://")) {
        (Some(r), _) => (false, r),
        (_, Some(r)) => (true, r),
        _ => return Err(Fail::Err("ValueError", format!("unknown url type: '{url}'"))),
    };
    let (host_port, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let default = if https { 443 } else { 80 };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) if !p.contains(']') => (h, p.parse().unwrap_or(default)),
        _ => (host_port, default),
    };
    let host = host.trim_matches(['[', ']']);
    let bad = |e: io::Error| Fail::Err(NO_CONNECTION, format!("<urlopen error {}>", io_text(&e)));
    let sock = tls::tcp(host, port, timeout).map_err(bad)?;
    if let Some(c) = cancel {
        c.guard(sock.try_clone()?);
    }
    let mut s = if https { tls::wrap(sock, host).map_err(bad)? } else { Stream::Plain(sock) };
    let slash = if path.starts_with('/') { "" } else { "/" };
    let mut head = format!("{} {slash}{path} HTTP/1.1\r\nHost: {host_port}\r\nUser-Agent: briefbot\r\nAccept-Encoding: identity\r\nConnection: close\r\n", if body.is_some() { "POST" } else { "GET" });
    for (k, v) in headers {
        head += &format!("{k}: {v}\r\n");
    }
    if let Some(b) = body {
        head += &format!("Content-Length: {}\r\n", b.len());
    }
    head += "\r\n";
    head += body.unwrap_or("");
    s.write_all(head.as_bytes()).and_then(|_| s.flush()).map_err(bad)?;
    let mut r = BufReader::with_capacity(64 << 10, s);
    let mut line = String::new();
    r.read_line(&mut line)?;
    if line.is_empty() {
        return Err(Fail::Err("RemoteDisconnected", "Remote end closed connection without response".into()));
    }
    let mut first = line.trim_end().splitn(3, ' ').skip(1);
    let status = first.next().and_then(|x| x.parse().ok()).ok_or_else(|| Fail::Err("BadStatusLine", line.trim_end().into()))?;
    let reason = first.next().unwrap_or("").to_string();
    let mut left = Left::ToEnd;
    loop {
        let mut l = String::new();
        r.read_line(&mut l)?;
        let l = l.trim_end();
        if l.is_empty() {
            break;
        }
        let Some((k, v)) = l.split_once(':') else { continue };
        if k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked") {
            left = Left::Chunk(0);
        } else if k.eq_ignore_ascii_case("content-length") && !matches!(left, Left::Chunk(_)) {
            left = Left::Bytes(v.trim().parse().unwrap_or(0));
        }
    }
    Ok(Answer { status, reason, body: r, left })
}
