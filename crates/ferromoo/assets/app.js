'use strict';
const $ = (id) => document.getElementById(id);
const enc = new TextEncoder();
let term, fit, ws, player = null;

function show(session) {
  $('login').hidden = session;
  $('session').hidden = !session;
}

function makeTerminal() {
  if (term) return;
  term = new Terminal({
    fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, "DejaVu Sans Mono", monospace',
    fontSize: 14,
    scrollback: 10000,
    screenReaderMode: $('reader').checked,
    theme: { background: '#14161a', foreground: '#d8dbe0', cursor: '#8fc7a1' },
    linkHandler: { activate: (_, url) => window.open(url, '_blank', 'noopener,noreferrer') },
  });
  fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.loadAddon(new WebLinksAddon.WebLinksAddon());
  term.open($('term'));
  term.onData((d) => {
    if (ws && ws.readyState === WebSocket.OPEN) ws.send(enc.encode(d));
    else if (d === '\r' && !ws) connect();
  });
  term.onResize(({ cols }) => {
    if (ws && ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ cols }));
  });
  new ResizeObserver(() => fit.fit()).observe($('term'));
}

function connect() {
  show(true);
  makeTerminal();
  fit.fit();
  $('who').textContent = player || 'Login screen';
  $('leave').textContent = player ? 'Log out' : 'Close';
  document.title = player ? player + ' - MOO' : 'MOO';
  const url = new URL('ws', location.href);
  url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
  url.searchParams.set('cols', term.cols);
  if (!player) url.searchParams.set('login', 1);
  const s = ws = new WebSocket(url);
  s.binaryType = 'arraybuffer';
  s.onmessage = (e) => term.write(new Uint8Array(e.data));
  s.onclose = () => {
    if (ws !== s) return;
    ws = null;
    term.write('\r\n\x1b[2mDisconnected. Press Enter to connect again.\x1b[0m\r\n');
  };
  term.focus();
}

$('form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const button = e.submitter;
  if (button) button.disabled = true;
  $('error').textContent = '';
  try {
    const r = await fetch('api/login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ name: $('name').value, password: $('password').value }),
    });
    const j = await r.json();
    if (r.ok) {
      player = j.name;
      $('password').value = '';
      connect();
    } else {
      $('error').textContent = j.error;
    }
  } catch {
    $('error').textContent = 'The server does not answer. Try again.';
  } finally {
    if (button) button.disabled = false;
  }
});

$('screen').addEventListener('click', () => {
  player = null;
  connect();
});

$('leave').addEventListener('click', async () => {
  const s = ws;
  ws = null;
  if (s) s.close();
  if (player) await fetch('api/logout', { method: 'POST' }).catch(() => {});
  player = null;
  term.reset();
  show(false);
  $('name').focus();
});

$('reader').checked = localStorage.getItem('reader') === '1';
$('reader').addEventListener('change', (e) => {
  localStorage.setItem('reader', e.target.checked ? '1' : '0');
  if (term) term.options.screenReaderMode = e.target.checked;
});

(async () => {
  try {
    player = (await (await fetch('api/session')).json()).name;
  } catch { /* show the login form */ }
  if (player) connect();
  else {
    show(false);
    $('name').focus();
  }
})();
