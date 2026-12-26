//! A LambdaMOO server with SSH, web and MCP access.

mod ansi;
mod mcp;
mod moo;
mod net;
mod out;
mod ssh;
mod telnet;
mod term;
mod web;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use moo_core::creds::Creds;
use moo_core::dbio;
use moo_core::value::{set_int32, Obj, Var};
use moo_core::vm::Outcome;
use moo_core::world::{NoHooks, Options, World, STACK};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Make a new world from a core database such as LambdaCore.
    Init(Init),
    /// Run the server.
    Serve(Serve),
    /// Load a database and report problems.
    Check { db: PathBuf },
    /// Run MOO code on a database while the server is stopped.
    Eval(Eval),
    /// Make an MCP token while the server is stopped.
    Token {
        #[arg(long, default_value = "world.db")]
        db: PathBuf,
        /// The player's name or number.
        player: String,
        #[arg(long, default_value = "")]
        label: String,
    },
}

#[derive(Args)]
struct Init {
    /// The core database to copy.
    #[arg(long)]
    core: PathBuf,
    #[arg(long, default_value = "world.db")]
    db: PathBuf,
    /// The password for the wizard. The default is a random one.
    #[arg(long, env = "MOO_WIZARD_PASSWORD")]
    wizard_password: Option<String>,
    /// Do not add the commands `@ssh-key` and `@token`.
    #[arg(long)]
    no_extras: bool,
}

#[derive(Args)]
struct Serve {
    #[arg(long, default_value = "world.db")]
    db: PathBuf,
    /// Address for SSH, or "off".
    #[arg(long, default_value = "127.0.0.1:2222")]
    ssh: String,
    /// Address for the web terminal and MCP, or "off".
    #[arg(long, default_value = "127.0.0.1:8080")]
    web: String,
    /// Address for plain telnet, or "off". Telnet does not hide passwords.
    #[arg(long, default_value = "off")]
    telnet: String,
    /// A public host name of the web server. MCP refuses other names.
    #[arg(long = "host")]
    hosts: Vec<String>,
    /// The header in which your proxy gives the client address, such as
    /// fly-client-ip or x-forwarded-for. Use it only behind a proxy.
    #[arg(long)]
    client_ip_header: Option<axum::http::HeaderName>,
    /// Expect a PROXY protocol header on each SSH connection.
    #[arg(long)]
    ssh_proxy_protocol: bool,
    #[command(flatten)]
    compat: Compat,
}

#[derive(Args, Clone)]
struct Compat {
    /// Permit open_network_connection() for wizards.
    #[arg(long)]
    outbound: bool,
    /// Wrap integers at 32 bits, as LambdaMOO 1.8 did.
    #[arg(long)]
    int32: bool,
    /// Make crypt() use the old DES hash for new passwords.
    #[arg(long)]
    classic_crypt: bool,
}

#[derive(Args)]
struct Eval {
    #[arg(long, default_value = "world.db")]
    db: PathBuf,
    /// Run as this player. The default is the first wizard.
    #[arg(long)]
    player: Option<String>,
    /// Save the database afterwards.
    #[arg(long)]
    save: bool,
    /// Code, or `@FILE` to read a file.
    code: String,
}

fn main() -> Result<()> {
    // Nested values and programs need a deep stack.
    let h = std::thread::Builder::new().stack_size(STACK).spawn(|| match Cli::parse().cmd {
        Cmd::Init(a) => init(a),
        Cmd::Serve(a) => serve(a),
        Cmd::Check { db } => {
            let (s, warnings) = dbio::load(&db)?;
            warnings.iter().for_each(|w| println!("warning: {w}"));
            let n = s.objects.iter().flatten().count();
            println!("{}: {n} objects, {} players, {} tasks", db.display(), s.users.len(), s.tasks.len());
            Ok(())
        }
        Cmd::Eval(a) => eval(a),
        Cmd::Token { db, player, label } => {
            let _lock = lock(&beside(&db, ".lock"))?;
            let w = offline(&db, Options::default())?;
            let who = find_player(&w, &player)?;
            let t = w.creds.lock().unwrap().create_token(who, &label, moo_core::world::now());
            let t = t.map_err(|e| anyhow::anyhow!(e.message()))?;
            println!("{t}");
            Ok(())
        }
    })?;
    h.join().unwrap_or_else(|_| std::process::exit(101))
}

fn beside(db: &Path, ext: &str) -> PathBuf {
    let mut n = db.as_os_str().to_owned();
    n.push(ext);
    n.into()
}

fn offline(db: &Path, mut opts: Options) -> Result<World> {
    opts.db_path = db.into();
    let (snap, warnings) = dbio::load(db).context("cannot load the database")?;
    warnings.iter().for_each(|w| eprintln!("warning: {w}"));
    let creds = Creds::load(beside(db, ".creds.json")).context("cannot read the credentials")?;
    let mut w = World::new(snap, opts, Arc::new(Mutex::new(creds)), Box::new(NoHooks { verbose: false }));
    w.stray = Some(vec![]);
    Ok(w)
}

fn find_player(w: &World, name: &str) -> Result<Obj> {
    let hit = match name.strip_prefix('#') {
        Some(n) => n.parse().ok().filter(|o| w.db.is_user(*o)),
        None => w.db.users.iter().copied().find(|o| w.is_named(*o, name)),
    };
    hit.with_context(|| format!("there is no player {name}"))
}
fn first_wizard(w: &World) -> Result<Obj> {
    let hit = w.db.users.iter().copied().find(|o| w.db.is_wizard(*o) && w.db.is_programmer(*o));
    hit.context("the database has no wizard who is a player")
}

/// Run code. Prints output, and fails if the code does.
fn run_code(w: &mut World, who: Obj, code: &str) -> Result<Var> {
    let r = w.eval_as(who, code);
    for l in w.stray.as_mut().map(std::mem::take).unwrap_or_default() {
        println!("{l}");
    }
    match r {
        Err(e) => bail!("{}", e.join("\n")),
        Ok((Outcome::Done, v, _)) => Ok(v),
        Ok((Outcome::Aborted, ..)) => bail!("the code stopped with an error"),
        Ok((Outcome::Blocked, ..)) => bail!("the code suspended, and this command cannot resume it"),
    }
}

fn eval(a: Eval) -> Result<()> {
    let _lock = if a.save { Some(lock(&beside(&a.db, ".lock"))?) } else { None };
    let mut w = offline(&a.db, Options::default())?;
    let who = match &a.player {
        Some(p) => find_player(&w, p)?,
        None => first_wizard(&w)?,
    };
    let code = match a.code.strip_prefix('@') {
        Some(f) => std::fs::read_to_string(f)?,
        None => a.code.clone(),
    };
    let v = run_code(&mut w, who, &code)?;
    println!("=> {}", v.literal());
    if a.save {
        w.snapshot().save(&a.db)?;
    }
    Ok(())
}

fn init(a: Init) -> Result<()> {
    if a.db.exists() {
        bail!("{} exists. Choose another name or remove it.", a.db.display());
    }
    let mut w = offline(&a.core, Options::default())?;
    let who = first_wizard(&w)?;
    let name = w.db.obj(who).name.to_string();
    let (pw, random) = match a.wizard_password {
        Some(p) => (p, false),
        None => {
            const SET: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
            ((0..16).map(|_| SET[w.random(SET.len() as u64) as usize] as char).collect(), true)
        }
    };
    if pw.is_empty() || pw.contains(char::is_whitespace) {
        bail!("cores split a login line at spaces, so the password cannot have a space in it");
    }
    let set = format!("player.password = crypt({}); return 1;", Var::str(pw.clone()).literal());
    match run_code(&mut w, who, &set) {
        Ok(_) if random => println!("The password of {name} is {pw}"),
        Ok(_) => println!("The password of {name} is set."),
        Err(_) => println!("This core has no .password property. Set the wizard's password yourself."),
    }
    if !a.no_extras {
        match run_code(&mut w, who, include_str!("../assets/extras.moo")) {
            Ok(v) => println!("{}", v.to_text()),
            Err(e) => println!("The extra commands do not fit this core: {e}"),
        }
    }
    w.snapshot().save(&a.db)?;
    println!("Wrote {}. Start it with: ferromoo serve --db {}", a.db.display(), a.db.display());
    Ok(())
}

fn address(s: &str) -> Result<Option<SocketAddr>> {
    if s.eq_ignore_ascii_case("off") {
        return Ok(None);
    }
    s.parse().map(Some).with_context(|| format!("\"{s}\" is not an address such as 127.0.0.1:8080"))
}

fn serve(a: Serve) -> Result<()> {
    let addrs = (address(&a.ssh)?, address(&a.web)?, address(&a.telnet)?);
    set_int32(a.compat.int32);
    let opts = Options {
        db_path: a.db.clone(),
        outbound: a.compat.outbound,
        classic_crypt: a.compat.classic_crypt,
    };
    // Two servers must not write the same file.
    let _lock = lock(&beside(&a.db, ".lock"))?;
    let t = std::time::Instant::now();
    let (snap, warnings) = dbio::load(&a.db).context("cannot load the database")?;
    warnings.iter().for_each(|w| eprintln!("warning: {w}"));
    let creds = Creds::load(beside(&a.db, ".creds.json")).context("cannot read the credentials")?;
    let creds = Arc::new(Mutex::new(creds));
    let n = snap.objects.len();

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let hooks = net::NetHooks::new(
        rt.handle().clone(),
        addrs.2.map_or(std::net::Ipv4Addr::LOCALHOST.into(), |a| a.ip()),
    );
    let slot = hooks.moo.clone();
    let mut w = World::new(snap, opts, creds.clone(), Box::new(hooks));
    let moo = moo::Moo::new(w.sender(), creds);
    let _ = slot.set(moo.clone());
    w.log(&format!("LOADED {} with {n} objects in {:.2?}", a.db.display(), t.elapsed()));

    let bind = |what: &str, addr: SocketAddr| {
        rt.block_on(tokio::net::TcpListener::bind(addr))
            .with_context(|| format!("cannot listen for {what} on {addr}"))
    };
    if let Some(addr) = addrs.0 {
        let l = bind("SSH", addr)?;
        w.log(&format!("SSH on {}", l.local_addr()?));
        let (moo, key) = (moo.clone(), beside(&a.db, ".ssh_host_key"));
        rt.spawn(async move { report("SSH", ssh::serve(l, moo, &key, a.ssh_proxy_protocol).await) });
    }
    if let Some(addr) = addrs.1 {
        let l = bind("the web", addr)?;
        let port = l.local_addr()?.port();
        w.log(&format!("Web terminal on http://{0} and MCP on http://{0}/mcp", l.local_addr()?));
        let _g = rt.enter();
        let mcp = mcp::router(moo.clone(), port, &a.hosts);
        let moo = moo.clone();
        rt.spawn(async move { report("web", web::serve(l, moo, a.client_ip_header, mcp).await) });
    }
    if let Some(addr) = addrs.2 {
        if !addr.ip().is_loopback() {
            w.log("*** Telnet sends passwords as plain text over the network.");
        }
        // Register it as the first listening point, so that listeners() has it.
        w.listen(0, Var::Int(addr.port() as i64), true)
            .map_err(|e| anyhow::anyhow!("cannot listen on {addr}: {}", e.message()))?;
    }
    rt.spawn(net::signals(moo));

    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.main_loop()));
    match r {
        Ok(r) => r.context("cannot save the database")?,
        Err(_) => {
            // The world can be inconsistent, so do not replace the database.
            let p = beside(&a.db, ".PANIC");
            let saved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.snapshot().save(&p)));
            eprintln!("*** PANIC. Dump on {}: {}", p.display(), matches!(saved, Ok(Ok(_))));
            std::process::exit(101);
        }
    }
    // Let the last lines reach the clients.
    rt.shutdown_timeout(std::time::Duration::from_secs(1));
    Ok(())
}

fn report(what: &str, r: Result<()>) {
    if let Err(e) = r {
        eprintln!("*** The {what} server stopped: {e:#}");
        std::process::exit(1);
    }
}

fn lock(path: &Path) -> Result<std::fs::File> {
    let f = std::fs::File::create(path)?;
    match f.try_lock() {
        Ok(()) => Ok(f),
        Err(_) => bail!("another server uses this database ({} is locked)", path.display()),
    }
}
