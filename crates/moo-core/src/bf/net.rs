//! Connections, the server and credentials.

use super::values::from_binary;
use super::*;
use crate::world::now;

/// Cores parse the first part as "major.minor.release".
pub const VERSION: &str = concat!("1.8.3+ferromoo-", env!("CARGO_PKG_VERSION"));

pub fn server_version(_: &mut Call) -> BfResult {
    ret(Var::str(VERSION))
}
pub fn server_log(c: &mut Call) -> BfResult {
    c.need_wizard()?;
    let mark = if c.truth(1) { "*** " } else { "" };
    c.w.log(&format!("{mark}> {}", c.str(0).as_str()));
    done()
}
pub fn memory_usage(_: &mut Call) -> BfResult {
    ret(Var::empty_list())
}
pub fn shutdown(c: &mut Call) -> BfResult {
    c.need_wizard()?;
    let mut m = format!("shutdown() called by {}", c.w.name_and_number(c.progr));
    if c.n() > 0 {
        m += &format!(": {}", c.str(0).as_str());
    }
    c.w.shutdown = Some(m);
    done()
}
pub fn dump_database(c: &mut Call) -> BfResult {
    c.need_wizard()?;
    c.w.checkpoint_wanted = true;
    done()
}
pub fn db_disk_size(c: &mut Call) -> BfResult {
    match std::fs::metadata(&c.w.opts.db_path) {
        Ok(m) => int(m.len() as i64),
        Err(_) => Ok(Package::Raise(
            Var::Err(E_QUOTA),
            "No database file(s) available".into(),
            Var::Int(0),
        )),
    }
}

pub fn open_network_connection(c: &mut Call) -> BfResult {
    c.need_wizard()?;
    if !c.w.opts.outbound {
        return Err(E_PERM);
    }
    let [Var::Str(host), Var::Int(port), ..] = c.args() else {
        return Err(if c.n() < 2 { E_ARGS } else { E_TYPE });
    };
    let port = u16::try_from(*port).map_err(|_| E_INVARG)?;
    Ok(Package::Suspend(Suspend::Connect(host.to_string(), port)))
}
pub fn connected_players(c: &mut Call) -> BfResult {
    let all = c.truth(0);
    let v = c.w.conns.iter().filter(|x| (all || x.connected_at.is_some()) && !x.closing);
    ret(Var::list(v.map(|x| Var::Obj(x.player)).collect()))
}
pub fn connected_seconds(c: &mut Call) -> BfResult {
    let t = c.w.live_conn(c.obj(0)).and_then(|x| x.connected_at).ok_or(E_INVARG)?;
    int(now() - t)
}
pub fn idle_seconds(c: &mut Call) -> BfResult {
    int(now() - c.w.live_conn(c.obj(0)).ok_or(E_INVARG)?.last_activity)
}
pub fn connection_name(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    c.need_self(o)?;
    ret(Var::str(c.w.live_conn(o).ok_or(E_INVARG)?.name.clone()))
}
pub fn notify(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    c.need_self(o)?;
    let line = c.str(1);
    let flush = !c.truth(2);
    if let Some(x) = c.w.live_conn(o) {
        let ok = if x.binary {
            x.out.raw(&from_binary(&line).ok_or(E_INVARG)?, flush)
        } else {
            x.out.line(&line, flush)
        };
        return ret(Var::bool(ok));
    }
    c.w.stray_output(o, &line);
    int(1)
}
pub fn boot_player(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    c.need_self(o)?;
    c.w.boot(o);
    done()
}
pub fn set_connection_option(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    c.need_self(o)?;
    let v = c.args()[2].clone();
    c.w.set_option(o, &c.str(1), &v)?;
    done()
}
pub fn connection_options(c: &mut Call) -> BfResult {
    let o = c.obj(0);
    if c.w.live_conn(o).is_none() {
        return Err(E_INVARG);
    }
    c.need_self(o)?;
    let opts = c.w.options(o);
    if c.n() == 1 {
        let pair = |(n, v): (&str, Var)| Var::list(vec![Var::str(n), v]);
        return ret(Var::list(opts.into_iter().map(pair).collect()));
    }
    let name = c.str(1);
    let hit = opts.into_iter().find(|(n, _)| n.eq_ignore_ascii_case(&name));
    ret(hit.ok_or(E_INVARG)?.1)
}
pub fn listen(c: &mut Call) -> BfResult {
    c.need_wizard()?;
    let (o, desc, print) = (c.obj(0), c.args()[1].clone(), c.truth(2));
    if !c.w.db.valid(o) || c.w.listeners.iter().any(|l| l.desc.equal(&desc, false)) {
        return Err(E_INVARG);
    }
    ret(c.w.listen(o, desc, print)?)
}
pub fn unlisten(c: &mut Call) -> BfResult {
    c.need_wizard()?;
    let desc = c.args()[0].clone();
    c.w.unlisten(&desc)?;
    done()
}
pub fn listeners(c: &mut Call) -> BfResult {
    let l = c.w.listeners.iter().rev();
    ret(Var::list(
        l.map(|l| Var::list(vec![Var::Obj(l.oid), l.desc.clone(), Var::bool(l.print)])).collect(),
    ))
}
pub fn buffered_output_length(c: &mut Call) -> BfResult {
    if c.n() == 0 {
        return int(crate::world::MAX_QUEUED_OUTPUT as i64);
    }
    let o = c.obj(0);
    let n = c.w.conn(o).ok_or(E_INVARG)?.out.buffered();
    c.need_self(o)?;
    int(n as i64)
}

// ---- Credentials ----
//
// These functions are not in LambdaMOO. A credential lets a person or an
// agent connect as a player without the player's password.

fn need_player(c: &Call) -> Result<Obj, ErrCode> {
    let o = c.obj(0);
    if !c.w.db.is_user(o) {
        return Err(E_INVARG);
    }
    c.need_self(o)?;
    Ok(o)
}
/// `create_token(player [, label])` returns a new secret for the MCP server.
pub fn create_token(c: &mut Call) -> BfResult {
    let o = need_player(c)?;
    let label = c.str(1);
    ret(Var::str(c.w.creds.lock().unwrap().create_token(o, &label, now())?))
}
/// `add_ssh_key(player, "ssh-ed25519 AAAA... comment")` returns the fingerprint.
pub fn add_ssh_key(c: &mut Call) -> BfResult {
    let o = need_player(c)?;
    let key = c.str(1);
    ret(Var::str(c.w.creds.lock().unwrap().add_ssh_key(o, &key, now())?))
}
/// `credentials(player)` returns `{{id, kind, label, created, last_used}, ...}`.
pub fn credentials(c: &mut Call) -> BfResult {
    let o = need_player(c)?;
    let creds = c.w.creds.lock().unwrap();
    let v = creds.of(o).map(|x| {
        Var::list(vec![
            Var::str(x.id.clone()),
            Var::str(x.kind()),
            Var::str(x.label.clone()),
            Var::Int(x.created),
            Var::Int(x.last_used),
        ])
    });
    ret(Var::list(v.collect()))
}
pub fn revoke_credential(c: &mut Call) -> BfResult {
    let o = need_player(c)?;
    if !c.w.creds.lock().unwrap().revoke(o, &c.str(1))? {
        return Err(E_INVARG);
    }
    done()
}
