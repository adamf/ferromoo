//! Tokens and SSH keys that let a client connect as a player.
//!
//! They are in a JSON file next to the database, not in the database, so a
//! copy of the database does not contain them. The file has a hash of each
//! token, never the token.

use std::path::PathBuf;

use base64::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::value::ErrCode::{self, *};
use crate::value::Obj;

const PREFIX: &str = "moo_";
const MAX_PER_PLAYER: usize = 50;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Secret {
    /// SHA-256 of the token, in hexadecimal.
    Token(String),
    /// The public key in base64.
    SshKey(String),
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Cred {
    pub id: String,
    pub player: Obj,
    pub label: String,
    pub created: i64,
    pub last_used: i64,
    pub secret: Secret,
}

impl Cred {
    pub fn kind(&self) -> &'static str {
        match self.secret {
            Secret::Token(_) => "token",
            Secret::SshKey(_) => "ssh-key",
        }
    }
}

#[derive(Default)]
pub struct Creds {
    path: Option<PathBuf>,
    list: Vec<Cred>,
}

fn hash(token: &str) -> String {
    Sha256::digest(token).iter().map(|b| format!("{b:02x}")).collect()
}

/// The `SHA256:...` fingerprint that `ssh-keygen -l` prints.
pub fn fingerprint(blob: &[u8]) -> String {
    format!("SHA256:{}", BASE64_STANDARD_NO_PAD.encode(Sha256::digest(blob)))
}

/// Parse `type base64 [comment]` and check that the two types agree.
fn parse_key(line: &str) -> Option<(Vec<u8>, String)> {
    let mut it = line.split_whitespace();
    let (kind, b64) = (it.next()?, it.next()?);
    let ok = matches!(
        kind,
        "ssh-ed25519" | "ssh-rsa" | "ecdsa-sha2-nistp256" | "ecdsa-sha2-nistp384"
            | "ecdsa-sha2-nistp521" | "sk-ssh-ed25519@openssh.com"
            | "sk-ecdsa-sha2-nistp256@openssh.com"
    );
    let blob = BASE64_STANDARD.decode(b64).ok()?;
    let n = u32::from_be_bytes(blob.get(..4)?.try_into().ok()?) as usize;
    if !ok || blob.get(4..4 + n)? != kind.as_bytes() {
        return None;
    }
    Some((blob, it.collect::<Vec<_>>().join(" ")))
}

impl Creds {
    pub fn load(path: PathBuf) -> std::io::Result<Creds> {
        let list = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(e),
        };
        Ok(Creds { path: Some(path), list })
    }

    fn save(&self) -> Result<(), ErrCode> {
        let Some(path) = &self.path else { return Ok(()) };
        let write = || -> std::io::Result<()> {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let tmp = path.with_extension("tmp");
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            f.write_all(&serde_json::to_vec_pretty(&self.list)?)?;
            f.sync_all()?;
            std::fs::rename(tmp, path)
        };
        write().map_err(|_| E_QUOTA)
    }

    fn add(&mut self, c: Cred) -> Result<(), ErrCode> {
        if self.of(c.player).count() >= MAX_PER_PLAYER {
            return Err(E_QUOTA);
        }
        self.list.push(c);
        self.save().inspect_err(|_| {
            self.list.pop();
        })
    }

    pub fn of(&self, player: Obj) -> impl Iterator<Item = &Cred> {
        self.list.iter().filter(move |c| c.player == player)
    }

    pub fn create_token(&mut self, player: Obj, label: &str, now: i64) -> Result<String, ErrCode> {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).map_err(|_| E_QUOTA)?;
        let token = format!("{PREFIX}{}", BASE64_URL_SAFE_NO_PAD.encode(b));
        let h = hash(&token);
        self.add(Cred {
            id: h[..8].into(),
            player,
            label: label.into(),
            created: now,
            last_used: 0,
            secret: Secret::Token(h),
        })?;
        Ok(token)
    }

    pub fn add_ssh_key(&mut self, player: Obj, line: &str, now: i64) -> Result<String, ErrCode> {
        let (blob, comment) = parse_key(line).ok_or(E_INVARG)?;
        let id = fingerprint(&blob);
        if self.of(player).any(|c| c.id == id) {
            return Ok(id);
        }
        self.add(Cred {
            id: id.clone(),
            player,
            label: comment,
            created: now,
            last_used: 0,
            secret: Secret::SshKey(BASE64_STANDARD.encode(blob)),
        })?;
        Ok(id)
    }

    /// The player that a token belongs to.
    pub fn check_token(&mut self, token: &str, now: i64) -> Option<Obj> {
        // The lookup compares hashes, so its timing does not help a guesser.
        let h = hash(token);
        let c = self
            .list
            .iter_mut()
            .find(|c| matches!(&c.secret, Secret::Token(t) if *t == h))?;
        let player = c.player;
        // Record the time at most once a minute, to keep writes few.
        if now - c.last_used >= 60 {
            c.last_used = now;
            let _ = self.save();
        }
        Some(player)
    }

    /// The players that have a public key.
    pub fn key_owners(&self, blob: &[u8]) -> Vec<Obj> {
        let b = BASE64_STANDARD.encode(blob);
        let has = |c: &&Cred| matches!(&c.secret, Secret::SshKey(k) if *k == b);
        self.list.iter().filter(has).map(|c| c.player).collect()
    }
    pub fn touch_key(&mut self, player: Obj, blob: &[u8], now: i64) {
        let id = fingerprint(blob);
        if let Some(c) = self.list.iter_mut().find(|c| c.player == player && c.id == id) {
            c.last_used = now;
            let _ = self.save();
        }
    }

    pub fn revoke(&mut self, player: Obj, id: &str) -> Result<bool, ErrCode> {
        let n = self.list.len();
        self.list.retain(|c| !(c.player == player && c.id == id));
        if self.list.len() == n {
            return Ok(false);
        }
        self.save().map(|_| true)
    }
    pub fn forget(&mut self, player: Obj) {
        let n = self.list.len();
        self.list.retain(|c| c.player != player);
        if self.list.len() != n {
            let _ = self.save();
        }
    }
    pub fn renumber(&mut self, old: Obj, new: Obj) {
        if old == new {
            return;
        }
        self.list.iter_mut().filter(|c| c.player == old).for_each(|c| c.player = new);
        let _ = self.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tokens_and_keys() {
        let mut c = Creds::default();
        let t = c.create_token(5, "bot", 1).unwrap();
        assert_eq!(c.check_token(&t, 2), Some(5));
        assert_eq!(c.check_token("moo_x", 2), None);
        let id = c.of(5).next().unwrap().id.clone();
        assert!(!c.revoke(6, &id).unwrap());
        assert!(c.revoke(5, &id).unwrap());
        assert_eq!(c.check_token(&t, 3), None);
        let mut blob = vec![0, 0, 0, 11];
        blob.extend(b"ssh-ed25519");
        blob.extend([0, 0, 0, 32]);
        blob.extend([7; 32]);
        let line = format!("ssh-ed25519 {} me@home", BASE64_STANDARD.encode(&blob));
        c.add_ssh_key(9, &line, 1).unwrap();
        assert_eq!(c.key_owners(&blob), [9]);
        assert!(c.add_ssh_key(9, "ssh-rsa AAAA", 1).is_err());
    }
}
