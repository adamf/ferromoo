//! The services that the world asks for: logs, listening points, outbound
//! connections, and signals.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use moo_core::bf::values::format_time;
use moo_core::value::ErrCode::{self, *};
use moo_core::value::{Obj, Var};
use moo_core::world::{now, ConnOut, Hooks};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Handle;
use tokio::task::JoinHandle;

use crate::moo::Moo;
use crate::out::OutQueue;
use crate::telnet;

pub struct NetHooks {
    rt: Handle,
    /// Set after the world exists, because each needs the other.
    pub moo: Arc<OnceLock<Moo>>,
    listeners: HashMap<i64, JoinHandle<()>>,
    /// The address that telnet ports use.
    ip: IpAddr,
}

impl NetHooks {
    pub fn new(rt: Handle, ip: IpAddr) -> NetHooks {
        NetHooks { rt, moo: Arc::default(), listeners: HashMap::new(), ip }
    }
    fn moo(&self) -> Moo {
        self.moo.get().expect("the handle is set at startup").clone()
    }
}

impl Hooks for NetHooks {
    fn log(&mut self, line: &str) {
        let t = format_time(now()).unwrap_or_default();
        // "Dec 25 16:23:46", as in LambdaMOO's log.
        eprintln!("{}: {line}", t.get(4..19).unwrap_or(""));
    }

    /// `listen()` in a program opens a plain telnet port, on the address that
    /// `--telnet` gives, or else on this computer only.
    fn listen(&mut self, oid: Obj, desc: &Var, print: bool) -> Result<(Var, String), ErrCode> {
        let Var::Int(port) = desc else { return Err(E_TYPE) };
        let port = u16::try_from(*port).map_err(|_| E_INVARG)?;
        let l = std::net::TcpListener::bind((self.ip, port)).map_err(|e| match e.kind() {
            std::io::ErrorKind::PermissionDenied => E_PERM,
            _ => E_QUOTA,
        })?;
        let port = l.local_addr().map_err(|_| E_QUOTA)?.port();
        l.set_nonblocking(true).map_err(|_| E_QUOTA)?;
        let _g = self.rt.enter();
        let l = TcpListener::from_std(l).map_err(|_| E_QUOTA)?;
        let moo = self.moo();
        let h = self.rt.spawn(async move {
            let _ = telnet::serve(l, moo, oid, print).await;
        });
        self.listeners.insert(port as i64, h);
        Ok((Var::Int(port as i64), format!("port {port}")))
    }
    fn unlisten(&mut self, desc: &Var) {
        if let Var::Int(p) = desc {
            if let Some(h) = self.listeners.remove(p) {
                h.abort();
            }
        }
    }

    fn connect(&mut self, task_id: i64, host: &str, port: u16) {
        let (moo, host) = (self.moo(), host.to_string());
        self.rt.spawn(async move {
            let c = TcpStream::connect((host.as_str(), port));
            let s = match tokio::time::timeout(Duration::from_secs(5), c).await {
                Ok(Ok(s)) => s,
                r => {
                    // A name that does not resolve is a bad argument.
                    let e = match r {
                        Ok(Err(e)) if e.raw_os_error().is_none() => E_INVARG,
                        _ => E_QUOTA,
                    };
                    moo.send(move |w| {
                        w.outbound_ready(task_id, Err(e));
                    });
                    return;
                }
            };
            let q = Arc::new(OutQueue::default());
            let local = s.local_addr().map_or(0, |a| a.port());
            let name = format!("port {local} to {host}, port {port}");
            let out: Arc<dyn ConnOut> = q.clone();
            let id = moo.with(move |w| w.outbound_ready(task_id, Ok((out, name)))).await;
            if let Ok(Some(id)) = id {
                telnet::run(s, q, moo, id).await;
            }
        });
    }
}

pub async fn signals(moo: Moo) {
    use tokio::signal::unix::{signal, SignalKind};
    let on = |k| signal(k).expect("signal handler");
    let (mut int, mut term) = (on(SignalKind::interrupt()), on(SignalKind::terminate()));
    let mut usr2 = on(SignalKind::user_defined2());
    loop {
        tokio::select! {
            _ = int.recv() => break,
            _ = term.recv() => break,
            _ = usr2.recv() => moo.send(|w| w.checkpoint_wanted = true),
        }
    }
    moo.send(|w| w.shutdown = Some("shutdown signal received".into()));
}
