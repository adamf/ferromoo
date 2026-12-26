//! A handle to the world thread for the network code.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use moo_core::creds::Creds;
use moo_core::value::{Obj, SYSTEM};
use moo_core::world::{ConnOut, Job, TaskEnd, World};
use tokio::sync::{mpsc, oneshot};

use crate::out::{Out, OutQueue};
use crate::term::{Event, Term};

#[derive(Clone)]
pub struct Moo {
    jobs: Sender<Job>,
    pub creds: Arc<Mutex<Creds>>,
    limiter: Arc<Limiter>,
}

/// How a client gets into the world.
#[derive(Clone, Copy, Debug)]
pub enum Entry {
    /// The core shows its login screen.
    Screen,
    /// The core has just checked the player's password.
    Password(Obj),
    /// An SSH key, a token or a web session. The core can still refuse.
    Credential(Obj),
}

/// The world thread has stopped.
#[derive(Debug)]
pub struct Gone;

impl Moo {
    pub fn new(jobs: Sender<Job>, creds: Arc<Mutex<Creds>>) -> Moo {
        Moo { jobs, creds, limiter: Arc::default() }
    }

    /// Run a function on the world thread and wait for its result.
    pub async fn with<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut World) -> T + Send + 'static,
    ) -> Result<T, Gone> {
        let (tx, rx) = oneshot::channel();
        self.send(move |w| {
            let _ = tx.send(f(w));
        });
        rx.await.map_err(|_| Gone)
    }
    /// Run a function on the world thread. Do not wait.
    pub fn send(&self, f: impl FnOnce(&mut World) + Send + 'static) {
        let _ = self.jobs.send(Box::new(f));
    }

    pub async fn open(&self, out: Arc<OutQueue>, name: String, entry: Entry) -> Result<u64, Gone> {
        self.with(move |w| {
            let id = w.open(out, name, SYSTEM, true, false);
            match entry {
                Entry::Screen => w.greet(id),
                Entry::Password(p) => {
                    w.login(id, p, true);
                }
                Entry::Credential(p) => {
                    w.login(id, p, false);
                }
            }
            id
        })
        .await
    }
    pub fn closed(&self, id: u64) {
        self.send(move |w| w.closed(id));
    }
    pub fn line(&self, id: u64, line: String, done: Option<oneshot::Sender<TaskEnd>>) {
        self.send(move |w| {
            let done = done.map(|d| -> moo_core::world::Done {
                Box::new(move |e| {
                    let _ = d.send(e);
                })
            });
            w.receive(id, line, done);
        });
    }

    /// Check a password, unless this address has failed too often.
    pub async fn check_password(&self, ip: IpAddr, conn: String, user: &str, pass: &str) -> Login {
        if !self.limiter.allowed(ip) {
            return Login::Blocked;
        }
        // The core splits a login line into words, so a name with a space or
        // an empty name cannot be right.
        if user.is_empty() || user.len() > 200 || pass.len() > 200 {
            return Login::Refused(vec![]);
        }
        let (u, p) = (user.to_string(), pass.to_string());
        match self.with(move |w| w.check_password(&conn, &u, &p)).await {
            Ok(Ok(o)) => {
                self.limiter.clear(ip);
                Login::Ok(o)
            }
            Ok(Err(lines)) => {
                self.limiter.failed(ip);
                Login::Refused(lines)
            }
            Err(Gone) => Login::Refused(vec!["The server is shutting down.".into()]),
        }
    }
    pub fn token_failed(&self, ip: IpAddr) {
        self.limiter.failed(ip);
    }
    pub fn allowed(&self, ip: IpAddr) -> bool {
        self.limiter.allowed(ip)
    }
}

pub enum Login {
    Ok(Obj),
    Refused(Vec<String>),
    Blocked,
}

const MAX_FAILURES: u32 = 10;
const WINDOW: Duration = Duration::from_secs(600);

/// Counts failed logins per address.
#[derive(Default)]
struct Limiter(Mutex<HashMap<IpAddr, (u32, Instant)>>);
impl Limiter {
    fn allowed(&self, ip: IpAddr) -> bool {
        let m = self.0.lock().unwrap();
        m.get(&ip).is_none_or(|(n, t)| *n < MAX_FAILURES || t.elapsed() > WINDOW)
    }
    fn failed(&self, ip: IpAddr) {
        let mut m = self.0.lock().unwrap();
        if m.len() > 10_000 {
            m.retain(|_, (_, t)| t.elapsed() <= WINDOW);
        }
        let e = m.entry(ip).or_insert((0, Instant::now()));
        if e.1.elapsed() > WINDOW {
            *e = (0, Instant::now());
        }
        e.0 += 1;
    }
    fn clear(&self, ip: IpAddr) {
        self.0.lock().unwrap().remove(&ip);
    }
}

/// The form that cores expect from `connection_name()`.
pub fn conn_name(port: u16, peer: std::net::SocketAddr) -> String {
    format!("port {port} from {}, port {}", peer.ip().to_canonical(), peer.port())
}

/// What a terminal client sends.
pub enum TermIn {
    Data(Vec<u8>),
    Resize(usize),
}

/// Run a terminal session until either side closes it.
pub async fn terminal(
    moo: Moo,
    name: String,
    entry: Entry,
    mut term: Term,
    mut input: mpsc::Receiver<TermIn>,
    output: mpsc::Sender<Vec<u8>>,
) {
    let q = Arc::new(OutQueue::default());
    let Ok(id) = moo.open(q.clone(), name, entry).await else { return };
    loop {
        let mut s = String::new();
        tokio::select! {
            o = q.next() => {
                let Some(mut o) = o else { break };
                // Take all the output that is ready, and draw one time.
                loop {
                    match o {
                        Out::Line(l) => term.print(&l, &mut s),
                        Out::Raw(b) => term.print_raw(&b, &mut s),
                        Out::Echo(on) => term.set_echo(on, &mut s),
                    }
                    if s.len() > 16_384 {
                        break;
                    }
                    match q.try_next() {
                        Some(n) => o = n,
                        None => break,
                    }
                }
            }
            i = input.recv() => match i {
                None => break,
                Some(TermIn::Resize(c)) => term.resize(c, &mut s),
                Some(TermIn::Data(b)) => {
                    let mut eof = false;
                    for e in term.input(&b, &mut s) {
                        match e {
                            Event::Line(l) => moo.line(id, l, None),
                            Event::Eof => eof = true,
                        }
                    }
                    if eof {
                        break;
                    }
                    // Give the world time to catch up with a large paste.
                    tokio::select! {
                        _ = q.wait_resumed() => {}
                        _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                    }
                }
            }
        }
        if !s.is_empty() && output.send(s.into_bytes()).await.is_err() {
            break;
        }
    }
    q.close();
    moo.closed(id);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_limiter_blocks_after_ten_failures() {
        let l = Limiter::default();
        let ip: IpAddr = "10.0.0.1".parse().unwrap();
        (0..9).for_each(|_| l.failed(ip));
        assert!(l.allowed(ip));
        l.failed(ip);
        assert!(!l.allowed(ip));
        l.clear(ip);
        assert!(l.allowed(ip));
    }
}
