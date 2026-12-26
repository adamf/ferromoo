//! SSH access: `ssh -p 2222 NAME@host`.

use std::borrow::Cow;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use moo_core::value::Obj;
use russh::keys::{ssh_key, PrivateKey, PublicKeyBase64};
use russh::server::{
    Auth, ChannelOpenHandle, Config, Handler, Msg, PublicKeyOffer, Session,
    VerifiedPublicKey,
};
use russh::{kex, Channel, ChannelId, MethodKind, MethodSet, Pty};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use crate::moo::{conn_name, terminal, Entry, Login, Moo, TermIn};
use crate::term::Term;

/// These names go to the core's login screen without a password, so that new
/// players and guests can get in.
const OPEN_NAMES: [&str; 4] = ["login", "guest", "new", "moo"];

/// Key exchanges that a quantum computer cannot break later from a recording.
/// Each one also has a classical part. There is no classical fallback, so
/// OpenSSH must be version 9.0 or newer.
const KEX: &[kex::Name] = &[
    kex::MLKEM768X25519_SHA256,
    kex::MLKEM768NISTP256_SHA256,
    kex::SNTRUP761X25519_SHA512,
    kex::SNTRUP761X25519_SHA512_OPENSSH,
    kex::EXTENSION_SUPPORT_AS_SERVER,
    kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
];

fn methods() -> MethodSet {
    MethodSet::from(&[MethodKind::PublicKey, MethodKind::Password][..])
}
/// Refuse this attempt. The client can try again with either method.
fn refuse() -> Auth {
    Auth::Reject { proceed_with_methods: Some(methods()), partial_success: false }
}

/// Load the host key, or make one the first time.
fn host_key(path: &Path) -> Result<PrivateKey> {
    if path.exists() {
        return russh::keys::load_secret_key(path, None)
            .with_context(|| format!("cannot read the SSH host key {}", path.display()));
    }
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed)?;
    let pair = ssh_key::private::Ed25519Keypair::from_seed(&seed);
    let key = PrivateKey::from(pair);
    key.write_openssh_file(path, ssh_key::LineEnding::LF)
        .with_context(|| format!("cannot write the SSH host key {}", path.display()))?;
    Ok(key)
}

pub async fn serve(l: TcpListener, moo: Moo, key: &Path, proxied: bool) -> Result<()> {
    let mut config = Config::default();
    config.keys = vec![host_key(key)?];
    config.methods = methods();
    config.auth_rejection_time = Duration::from_secs(1);
    config.auth_rejection_time_initial = Some(Duration::ZERO);
    config.max_auth_attempts = 6;
    config.max_channels = 4;
    config.inactivity_timeout = None;
    config.keepalive_interval = Some(Duration::from_secs(30));
    config.keepalive_max = 4;
    config.nodelay = true;
    config.preferred.kex = Cow::Borrowed(KEX);
    let port = l.local_addr()?.port();
    let config = Arc::new(config);
    loop {
        let (mut stream, addr) = match l.accept().await {
            Ok(x) => x,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        let (moo, config) = (moo.clone(), config.clone());
        tokio::spawn(async move {
            let _ = stream.set_nodelay(true);
            let mut peer = addr;
            if proxied {
                let h = tokio::time::timeout(Duration::from_secs(5), proxy_header(&mut stream));
                match h.await {
                    Ok(Some(p)) => peer = p,
                    _ => return,
                }
            }
            let client =
                Client { moo, port, peer, entry: Entry::Screen, channel: None, cols: None, input: None };
            if let Ok(s) = russh::server::run_stream(config, stream, client).await {
                let _ = s.await;
            }
        });
    }
}

/// Read a version 1 PROXY header: `PROXY TCP4 <from> <to> <port> <port>`.
async fn proxy_header(s: &mut (impl AsyncRead + Unpin)) -> Option<SocketAddr> {
    let mut b = Vec::new();
    // The header has at most 107 bytes. Do not read past its end.
    while !b.ends_with(b"\r\n") {
        if b.len() >= 107 {
            return None;
        }
        b.push(s.read_u8().await.ok()?);
    }
    let line = String::from_utf8(b).ok()?;
    let w: Vec<&str> = line.split_whitespace().collect();
    match w[..] {
        ["PROXY", "TCP4" | "TCP6", from, _, port, _] => {
            Some(SocketAddr::new(from.parse().ok()?, port.parse().ok()?))
        }
        _ => None,
    }
}

struct Client {
    moo: Moo,
    port: u16,
    peer: SocketAddr,
    entry: Entry,
    channel: Option<Channel<Msg>>,
    cols: Option<usize>,
    input: Option<mpsc::Sender<TermIn>>,
}

impl Client {
    /// The player that this key can log in as, for the name that was given.
    async fn key_owner(&self, user: &str, key: &ssh_key::PublicKey) -> Option<Obj> {
        let owners = self.moo.creds.lock().unwrap().key_owners(&key.public_key_bytes());
        if owners.is_empty() {
            return None;
        }
        let user = user.to_string();
        let named = self
            .moo
            .with(move |w| {
                let users: Vec<Obj> = owners.into_iter().filter(|o| w.db.is_user(*o)).collect();
                let hit = users.iter().copied().find(|o| w.is_named(*o, &user));
                // A key that belongs to one player works with any name.
                hit.or(if users.len() == 1 { Some(users[0]) } else { None })
            })
            .await;
        named.ok().flatten()
    }
}

impl Handler for Client {
    type Error = russh::Error;

    async fn auth_none(&mut self, user: &str) -> Result<Auth, Self::Error> {
        if OPEN_NAMES.iter().any(|n| n.eq_ignore_ascii_case(user)) {
            return Ok(Auth::Accept);
        }
        Ok(refuse())
    }
    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        let name = conn_name(self.port, self.peer);
        match self.moo.check_password(self.peer.ip(), name, user, password).await {
            Login::Ok(o) => {
                self.entry = Entry::Password(o);
                Ok(Auth::Accept)
            }
            _ => Ok(refuse()),
        }
    }
    async fn auth_publickey_offered(
        &mut self,
        user: &str,
        offer: PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(match self.key_owner(user, offer.public_key).await {
            Some(_) => Auth::Accept,
            None => refuse(),
        })
    }
    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        let Some(o) = self.key_owner(user, key.public_key).await else {
            return Ok(refuse());
        };
        self.entry = Entry::Credential(o);
        let now = moo_core::world::now();
        self.moo.creds.lock().unwrap().touch_key(o, &key.public_key.public_key_bytes(), now);
        Ok(Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channel = Some(channel);
        reply.accept().await;
        Ok(())
    }
    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _: &str,
        cols: u32,
        _: u32,
        _: u32,
        _: u32,
        _: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.cols = Some(if cols == 0 { 80 } else { cols as usize });
        session.channel_success(channel)
    }
    async fn window_change_request(
        &mut self,
        _: ChannelId,
        cols: u32,
        _: u32,
        _: u32,
        _: u32,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(i) = &self.input {
            let _ = i.try_send(TermIn::Resize(cols as usize));
        }
        Ok(())
    }

    async fn shell_request(
        &mut self,
        id: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.input.is_some() || self.channel.take().is_none() {
            return session.channel_failure(id);
        }
        session.channel_success(id)?;
        let (in_tx, in_rx) = mpsc::channel(64);
        let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
        self.input = Some(in_tx);
        let handle = session.handle();
        tokio::spawn(async move {
            while let Some(b) = out_rx.recv().await {
                if handle.data(id, b).await.is_err() {
                    return;
                }
            }
            let _ = handle.exit_status_request(id, 0).await;
            let _ = handle.eof(id).await;
            let _ = handle.close(id).await;
        });
        let term = Term::new(self.cols.is_some(), self.cols.unwrap_or(80));
        let name = conn_name(self.port, self.peer);
        tokio::spawn(terminal(self.moo.clone(), name, self.entry, term, in_rx, out_tx));
        Ok(())
    }
    async fn exec_request(
        &mut self,
        id: ChannelId,
        _: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.extended_data(id, 1, &b"This server has no command mode. Connect without a command.\r\n"[..])?;
        session.channel_failure(id)?;
        session.close(id)
    }

    async fn data(&mut self, _: ChannelId, d: &[u8], _: &mut Session) -> Result<(), Self::Error> {
        if let Some(i) = &self.input {
            let _ = i.send(TermIn::Data(d.into())).await;
        }
        Ok(())
    }
    async fn channel_eof(&mut self, _: ChannelId, _: &mut Session) -> Result<(), Self::Error> {
        // A pipe such as `echo look | ssh ...` closes its input early. Keep
        // the session for a moment so that the answer can arrive.
        if let Some(i) = self.input.take() {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                drop(i);
            });
        }
        Ok(())
    }
    async fn channel_close(&mut self, _: ChannelId, _: &mut Session) -> Result<(), Self::Error> {
        self.input = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn reads_the_proxy_header() {
        let mut s = &b"PROXY TCP4 203.0.113.9 10.0.0.1 5555 22\r\nSSH-2.0"[..];
        assert_eq!(proxy_header(&mut s).await, Some("203.0.113.9:5555".parse().unwrap()));
        assert_eq!(s, b"SSH-2.0");
        assert_eq!(proxy_header(&mut &b"SSH-2.0-x\r\n"[..]).await, None);
    }
}
