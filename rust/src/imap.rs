//! A small read-only IMAP client over TLS (login, EXAMINE, SEARCH, FETCH with literals).
#![allow(dead_code)]
use crate::tls::{self, Stream};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::time::Duration;

pub struct Imap {
    io: BufReader<Stream>,
    tag: u32,
    /// Untagged lines of the last command: the text, and any literals it carried.
    pub lines: Vec<(String, Vec<Vec<u8>>)>,
}

/// The server answered NO or BAD (imaplib.IMAP4.error).
#[derive(Debug)]
pub struct Refused(pub String);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Refused {}

type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const MAX_LITERAL: usize = 200 << 20;

pub fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

impl Imap {
    pub fn connect(host: &str, port: u16, timeout: Duration) -> io::Result<Self> {
        let sock = tls::tcp(host, port, timeout)?;
        let mut s = Imap { io: BufReader::new(tls::wrap(sock, host)?), tag: 0, lines: vec![] };
        let (hello, _) = s.line()?;
        if !hello.starts_with("* OK") && !hello.starts_with("* PREAUTH") {
            return Err(io::Error::other(hello));
        }
        Ok(s)
    }

    /// One logical line; `{n}` literals inside it are read and returned separately.
    fn line(&mut self) -> io::Result<(String, Vec<Vec<u8>>)> {
        let (mut text, mut lits) = (String::new(), vec![]);
        loop {
            let mut raw = vec![];
            if self.io.read_until(b'\n', &mut raw)? == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "socket error: EOF"));
            }
            while matches!(raw.last(), Some(b'\n' | b'\r')) {
                raw.pop();
            }
            let part = String::from_utf8_lossy(&raw).into_owned();
            let n = part.strip_suffix('}').and_then(|p| p.rsplit_once('{')).and_then(|(_, n)| n.parse::<usize>().ok());
            text.push_str(&part);
            let Some(n) = n else { return Ok((text, lits)) };
            if n > MAX_LITERAL {
                return Err(io::Error::other("the server sent an oversized literal"));
            }
            let mut lit = Vec::with_capacity(n.min(1 << 20));
            if (&mut self.io).take(n as u64).read_to_end(&mut lit)? < n {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "socket error: EOF"));
            }
            lits.push(lit);
        }
    }

    /// Runs a command; `Ok(Err(text))` when the server says NO.
    fn run(&mut self, cmd: &str) -> Res<Result<(), String>> {
        if cmd.contains(['\r', '\n']) {
            return Err("line breaks are not allowed in IMAP commands".into());
        }
        self.tag += 1;
        let tag = format!("A{:04}", self.tag);
        self.io.get_mut().write_all(format!("{tag} {cmd}\r\n").as_bytes())?;
        self.io.get_mut().flush()?;
        self.lines.clear();
        loop {
            let (text, lits) = self.line()?;
            if let Some(rest) = text.strip_prefix(&tag) {
                let rest = rest.trim_start();
                let (status, msg) = rest.split_once(' ').unwrap_or((rest, ""));
                return match status.to_ascii_uppercase().as_str() {
                    "OK" => Ok(Ok(())),
                    "NO" => Ok(Err(msg.to_string())),
                    _ => Err(Box::new(Refused(format!("{} command error: {status} [{}]", cmd.split(' ').next().unwrap_or(""), crate::pyjson::bytes_repr(msg.as_bytes()))))),
                };
            }
            self.lines.push((text, lits));
        }
    }

    pub fn login(&mut self, user: &str, pw: &str) -> Res<()> {
        self.run(&format!("LOGIN {} {}", quote(user), quote(pw)))?.map_err(|m| Refused(crate::pyjson::bytes_repr(m.as_bytes())).into())
    }

    /// Open a folder read-only. `mailbox` is already quoted if it needs to be.
    pub fn examine(&mut self, mailbox: &str) -> Res<bool> {
        Ok(self.run(&format!("EXAMINE {mailbox}"))?.is_ok())
    }

    /// Number of messages, from the last EXAMINE.
    pub fn exists(&self) -> String {
        self.lines.iter().rev().find_map(|(l, _)| l.strip_prefix("* ")?.strip_suffix(" EXISTS").map(String::from)).unwrap_or_else(|| "0".into())
    }

    pub fn uidvalidity(&self) -> String {
        self.lines.iter().find_map(|(l, _)| l.split_once("[UIDVALIDITY ").map(|(_, r)| r.split(']').next().unwrap_or("0").to_string())).unwrap_or_else(|| "0".into())
    }

    /// `prefix` is "" or "UID ".
    pub fn search(&mut self, prefix: &str, criteria: &str) -> Res<Vec<String>> {
        self.run(&format!("{prefix}SEARCH {criteria}"))?.map_err(Refused)?;
        Ok(self.lines.iter().filter_map(|(l, _)| l.strip_prefix("* SEARCH")).flat_map(|l| l.split_whitespace()).map(String::from).collect())
    }

    /// Each FETCH answer that carried a literal: (line text, first literal).
    pub fn fetch(&mut self, prefix: &str, ids: &str, what: &str) -> Res<Vec<(String, Vec<u8>)>> {
        self.run(&format!("{prefix}FETCH {ids} {what}"))?.map_err(Refused)?;
        Ok(self.lines.drain(..).filter_map(|(l, mut lits)| if lits.is_empty() { None } else { Some((l, lits.swap_remove(0))) }).collect())
    }

    pub fn logout(mut self) {
        let _ = self.run("LOGOUT");
    }
}
