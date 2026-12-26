//! Plain TCP connections, for existing MOO clients and for programs.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use anyhow::Result;
use moo_core::bf::values::to_binary;
use moo_core::value::Obj;
use moo_core::world::ConnOut;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::ansi;
use crate::moo::{conn_name, Moo};
use crate::out::{Out, OutQueue};

const IAC: u8 = 255;
const WILL: u8 = 251;
const WONT: u8 = 252;
const SB: u8 = 250;
const SE: u8 = 240;
const ECHO: u8 = 1;
const MAX_LINE: usize = 65_536;

pub async fn serve(l: TcpListener, moo: Moo, listener: Obj, print: bool) -> Result<()> {
    let port = l.local_addr()?.port();
    loop {
        let (s, peer) = match l.accept().await {
            Ok(x) => x,
            Err(_) => {
                // Usually too many open files. Wait for some to close.
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            }
        };
        let moo = moo.clone();
        tokio::spawn(async move {
            let q = Arc::new(OutQueue::default());
            let (out, name) = (q.clone(), conn_name(port, peer));
            let id = moo
                .with(move |w| {
                    let id = w.open(out, name, listener, print, false);
                    w.greet(id);
                    id
                })
                .await;
            if let Ok(id) = id {
                run(s, q, moo, id).await;
            }
        });
    }
}

#[derive(Default)]
enum Telnet {
    #[default]
    Data,
    Iac,
    Option,
    Sub,
    SubIac,
}

/// Splits bytes into lines and removes telnet commands.
#[derive(Default)]
struct Lines {
    buf: Vec<u8>,
    last_cr: bool,
    state: Telnet,
}
impl Lines {
    fn feed(&mut self, data: &[u8]) -> Vec<String> {
        let mut out = vec![];
        for &b in data {
            match self.state {
                Telnet::Data if b == IAC => self.state = Telnet::Iac,
                Telnet::Data => {
                    let cr = std::mem::replace(&mut self.last_cr, b == b'\r');
                    if b == b'\r' || (b == b'\n' && !cr) || self.buf.len() >= MAX_LINE {
                        out.push(decode(&std::mem::take(&mut self.buf)));
                    }
                    if b != b'\r' && b != b'\n' {
                        self.buf.push(b);
                    }
                }
                Telnet::Iac => {
                    self.state = match b {
                        WILL..=254 => Telnet::Option,
                        SB => Telnet::Sub,
                        _ => Telnet::Data,
                    }
                }
                Telnet::Option => self.state = Telnet::Data,
                Telnet::Sub if b == IAC => self.state = Telnet::SubIac,
                Telnet::Sub => {}
                Telnet::SubIac => self.state = if b == SE { Telnet::Data } else { Telnet::Sub },
            }
        }
        out
    }
}
/// UTF-8, or Latin-1 from an old client. Control characters are removed.
fn decode(b: &[u8]) -> String {
    let keep = |c: &char| *c == '\t' || !c.is_control();
    match std::str::from_utf8(b) {
        Ok(s) => s.chars().filter(keep).collect(),
        Err(_) => b.iter().map(|c| *c as char).filter(keep).collect(),
    }
}

pub async fn run(s: TcpStream, q: Arc<OutQueue>, moo: Moo, id: u64) {
    let _ = s.set_nodelay(true);
    let (mut r, mut w) = s.into_split();
    let q2 = q.clone();
    let writer = tokio::spawn(async move {
        while let Some(o) = q2.next().await {
            let ok = match o {
                Out::Line(l) => w.write_all((ansi::clean(&l) + "\r\n").as_bytes()).await,
                Out::Raw(b) => w.write_all(&b).await,
                Out::Echo(on) => w.write_all(&[IAC, if on { WONT } else { WILL }, ECHO]).await,
            };
            if ok.is_err() {
                break;
            }
        }
        let _ = w.shutdown().await;
    });
    let mut lines = Lines::default();
    let mut buf = [0u8; 8192];
    loop {
        q.wait_resumed().await;
        let n = tokio::select! {
            r = r.read(&mut buf) => match r {
                Ok(n) if n > 0 => n,
                _ => break,
            },
            _ = closed(&q) => break,
        };
        if q.is_binary.load(Ordering::Acquire) {
            moo.line(id, to_binary(&buf[..n]), None);
            continue;
        }
        for l in lines.feed(&buf[..n]) {
            moo.line(id, l, None);
        }
    }
    moo.closed(id);
    q.close();
    // Give the last lines time to go out.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), writer).await;
}
async fn closed(q: &OutQueue) {
    while !q.is_closed() {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn splits_lines_and_drops_telnet_commands() {
        let mut l = Lines::default();
        assert_eq!(l.feed(b"look\r\nsay h\xff\xfb\x01i\r"), ["look", "say hi"]);
        assert_eq!(l.feed(b"\nx\ny"), ["x"]);
        assert_eq!(l.feed(b"\xff\xfa\x1fab\xff\xf0z\x07\n"), ["yz"]);
        assert_eq!(l.feed("é\n".as_bytes()), ["é"]);
        assert_eq!(l.feed(b"\xe9\n"), ["é"]);
    }
}
