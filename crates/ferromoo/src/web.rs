//! The web terminal, and the HTTP server that also carries MCP.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use moo_core::value::Obj;
use serde::Deserialize;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use crate::moo::{conn_name, terminal, Entry, Login, Moo, TermIn};
use crate::term::Term;

const COOKIE: &str = "moo_session";
const SESSION: Duration = Duration::from_secs(7 * 24 * 3600);

#[derive(Clone)]
struct WebSession {
    player: Obj,
    /// If the player is gone and the number has a new owner, this differs.
    name: String,
    expires: Instant,
    /// The password was checked, and the session is not used yet.
    fresh: bool,
}

#[derive(Clone)]
pub struct Web {
    pub moo: Moo,
    pub port: u16,
    /// The header in which a proxy gives the client address.
    pub ip_header: Option<HeaderName>,
    sessions: Arc<Mutex<HashMap<String, WebSession>>>,
}

/// The address of the client, behind a proxy if there is one.
#[derive(Clone, Copy)]
pub struct Peer(pub SocketAddr);

pub async fn serve(l: TcpListener, moo: Moo, ip_header: Option<HeaderName>, mcp: Router) -> Result<()> {
    let web = Web { moo, port: l.local_addr()?.port(), ip_header, sessions: Arc::default() };
    let asset = |mime: &'static str, body: &'static str| {
        get(move || async move {
            ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "no-cache")], body)
        })
    };
    const JS: &str = "text/javascript; charset=utf-8";
    const CSS: &str = "text/css; charset=utf-8";
    let app = Router::new()
        .route("/", asset("text/html; charset=utf-8", include_str!("../assets/index.html")))
        .route("/app.js", asset(JS, include_str!("../assets/app.js")))
        .route("/app.css", asset(CSS, include_str!("../assets/app.css")))
        .route("/xterm.js", asset(JS, include_str!("../assets/xterm.js")))
        .route("/xterm.css", asset(CSS, include_str!("../assets/xterm.css")))
        .route("/addon-fit.js", asset(JS, include_str!("../assets/addon-fit.js")))
        .route("/addon-web-links.js", asset(JS, include_str!("../assets/addon-web-links.js")))
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/session", get(session))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/ws", get(socket))
        .with_state(web.clone())
        .merge(mcp)
        .layer(middleware::from_fn_with_state(web, common));
    axum::serve(l, app.into_make_service_with_connect_info::<SocketAddr>()).await?;
    Ok(())
}

/// Find the client address and add the security headers.
async fn common(
    State(web): State<Web>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    mut req: Request,
    next: Next,
) -> Response {
    let mut peer = addr;
    if let Some(name) = &web.ip_header {
        // If there is a list, the proxy added its own entry at the end.
        let v = req.headers().get_all(name).iter().next_back().and_then(|v| v.to_str().ok());
        let ip = v.and_then(|v| v.rsplit(',').next()).and_then(|v| v.trim().parse::<IpAddr>().ok());
        if let Some(ip) = ip {
            peer.set_ip(ip);
        }
    }
    req.extensions_mut().insert(Peer(peer));
    let mut r = next.run(req).await;
    let h = r.headers_mut();
    for (k, v) in [
        (
            "content-security-policy",
            "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
             connect-src 'self'; img-src 'self' data:; font-src 'self'; \
             base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
        ),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
    ] {
        h.insert(HeaderName::from_static(k), HeaderValue::from_static(v));
    }
    r
}

fn cookie(h: &HeaderMap) -> Option<&str> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

/// A browser sends `Origin` with every POST and WebSocket request. If it is
/// not this site, some other page made the request.
fn same_origin(h: &HeaderMap) -> bool {
    let Some(origin) = h.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else { return true };
    let host = h.get(header::HOST).and_then(|v| v.to_str().ok());
    let from = origin.split_once("://").map(|x| x.1);
    from.is_some() && from == host
}

fn set_cookie(h: &HeaderMap, value: &str, age: u64) -> (HeaderName, String) {
    // The browser talks TLS to the proxy, if there is one.
    let https = h.get("x-forwarded-proto").is_some_and(|v| v.as_bytes().starts_with(b"https"));
    let secure = if https { "; Secure" } else { "" };
    let c = format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={age}{secure}");
    (header::SET_COOKIE, c)
}

impl Web {
    fn find(&self, h: &HeaderMap) -> Option<WebSession> {
        let mut m = self.sessions.lock().unwrap();
        m.retain(|_, s| s.expires > Instant::now());
        m.get(cookie(h)?).cloned()
    }
    async fn valid(&self, h: &HeaderMap) -> Option<WebSession> {
        let s = self.find(h)?;
        let (p, n) = (s.player, s.name.clone());
        let ok = self.moo.with(move |w| w.db.is_user(p) && w.db.obj(p).name.as_str() == n).await;
        ok.unwrap_or(false).then_some(s)
    }
}

async fn session(State(web): State<Web>, h: HeaderMap) -> Response {
    Json(json!({ "name": web.valid(&h).await.map(|s| s.name) })).into_response()
}

#[derive(Deserialize)]
struct LoginForm {
    name: String,
    password: String,
}

async fn login(
    State(web): State<Web>,
    axum::Extension(Peer(peer)): axum::Extension<Peer>,
    h: HeaderMap,
    Json(f): Json<LoginForm>,
) -> Response {
    let fail = |code, m: String| (code, Json(json!({ "error": m }))).into_response();
    if !same_origin(&h) {
        return fail(StatusCode::FORBIDDEN, "This request came from another site.".into());
    }
    let conn = conn_name(web.port, peer);
    match web.moo.check_password(peer.ip(), conn, f.name.trim(), &f.password).await {
        Login::Blocked => fail(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many failed logins from your address. Try again in 10 minutes.".into(),
        ),
        Login::Refused(lines) => {
            let text: Vec<String> = lines.iter().map(|l| crate::ansi::strip(l)).collect();
            let m = text.join("\n");
            let m = if m.trim().is_empty() { "The name or the password is wrong.".into() } else { m };
            fail(StatusCode::UNAUTHORIZED, m)
        }
        Login::Ok(player) => {
            let Ok(name) = web.moo.with(move |w| w.db.obj(player).name.to_string()).await else {
                return fail(StatusCode::SERVICE_UNAVAILABLE, "The server is shutting down.".into());
            };
            let mut b = [0u8; 32];
            if getrandom::fill(&mut b).is_err() {
                return fail(StatusCode::INTERNAL_SERVER_ERROR, "No random numbers.".into());
            }
            let id: String = b.iter().map(|x| format!("{x:02x}")).collect();
            let s = WebSession { player, name: name.clone(), expires: Instant::now() + SESSION, fresh: true };
            web.sessions.lock().unwrap().insert(id.clone(), s);
            let c = set_cookie(&h, &id, SESSION.as_secs());
            ([c], Json(json!({ "name": name }))).into_response()
        }
    }
}
async fn logout(State(web): State<Web>, h: HeaderMap) -> Response {
    if !same_origin(&h) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(c) = cookie(&h) {
        web.sessions.lock().unwrap().remove(c);
    }
    ([set_cookie(&h, "", 0)], StatusCode::NO_CONTENT).into_response()
}

#[derive(Deserialize)]
struct WsQuery {
    cols: Option<usize>,
    /// Go to the login screen, even with a session.
    login: Option<u8>,
}
async fn socket(
    State(web): State<Web>,
    axum::Extension(Peer(peer)): axum::Extension<Peer>,
    Query(q): Query<WsQuery>,
    h: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !same_origin(&h) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let entry = if q.login.is_some() {
        Entry::Screen
    } else {
        match web.valid(&h).await {
            Some(s) if s.fresh => Entry::Password(s.player),
            Some(s) => Entry::Credential(s.player),
            None => return StatusCode::UNAUTHORIZED.into_response(),
        }
    };
    if let Some(c) = cookie(&h) {
        if let Some(s) = web.sessions.lock().unwrap().get_mut(c) {
            s.fresh = false;
        }
    }
    let name = conn_name(web.port, peer);
    let term = Term::new(true, q.cols.unwrap_or(80).clamp(1, 1000));
    ws.max_message_size(1 << 20).on_upgrade(move |s| bridge(s, web.moo, name, entry, term))
}

#[derive(Deserialize)]
struct Resize {
    cols: usize,
}

/// Binary messages are terminal data. Text messages are JSON.
async fn bridge(ws: WebSocket, moo: Moo, name: String, entry: Entry, term: Term) {
    let (mut tx, mut rx) = ws.split();
    let (in_tx, in_rx) = mpsc::channel(64);
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
    let session = tokio::spawn(terminal(moo, name, entry, term, in_rx, out_tx));
    let writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval(Duration::from_secs(30));
        loop {
            let m = tokio::select! {
                b = out_rx.recv() => match b {
                    Some(b) => Message::Binary(b.into()),
                    None => break,
                },
                _ = ping.tick() => Message::Ping(Default::default()),
            };
            if tx.send(m).await.is_err() {
                return;
            }
        }
        let _ = tx.close().await;
    });
    loop {
        // A browser answers each ping, so silence means that it is gone.
        let m = tokio::time::timeout(Duration::from_secs(90), rx.next()).await;
        let i = match m {
            Ok(Some(Ok(Message::Binary(b)))) => TermIn::Data(b.to_vec()),
            Ok(Some(Ok(Message::Text(t)))) => match serde_json::from_str::<Resize>(&t) {
                Ok(r) => TermIn::Resize(r.cols.clamp(1, 1000)),
                Err(_) => continue,
            },
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
            _ => break,
        };
        if in_tx.send(i).await.is_err() {
            break;
        }
    }
    drop(in_tx);
    let _ = session.await;
    let _ = writer.await;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn origins_and_cookies() {
        let mut h = HeaderMap::new();
        h.insert("host", "moo.example.com".parse().unwrap());
        assert!(same_origin(&h));
        h.insert("origin", "https://moo.example.com".parse().unwrap());
        assert!(same_origin(&h));
        h.insert("origin", "https://evil.example.com".parse().unwrap());
        assert!(!same_origin(&h));
        h.insert("origin", "null".parse().unwrap());
        assert!(!same_origin(&h));
        h.insert("cookie", "a=b; moo_session=xyz; c=d".parse().unwrap());
        assert_eq!(cookie(&h), Some("xyz"));
    }
}
