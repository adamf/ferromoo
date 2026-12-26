#!/bin/bash
# Put a world on Fly.io, or update one, and check the result.
# usage: deploy/fly.sh APP-NAME [REGION]
set -euo pipefail
APP=${1:?usage: deploy/fly.sh APP-NAME [REGION]}
REGION=${2:-sjc}
cd "$(dirname "$0")/.."
fly auth whoami

if ! fly status --app "$APP" >/dev/null 2>&1; then
  fly apps create "$APP" --org personal
fi
if ! fly volumes list --app "$APP" | grep -q moo_data; then
  fly volumes create moo_data --app "$APP" --region "$REGION" --size 1 --yes
fi
# The first password of the wizard. It stays on this computer and in Fly's secrets.
PW="$HOME/.ferromoo/$APP.wizard-password"
if ! fly secrets list --app "$APP" | grep -q MOO_WIZARD_PASSWORD; then
  mkdir -p "$HOME/.ferromoo" && chmod 700 "$HOME/.ferromoo"
  [ -s "$PW" ] || (umask 077; openssl rand -hex 12 > "$PW")
  echo "MOO_WIZARD_PASSWORD=$(cat "$PW")" | fly secrets import --app "$APP" --stage
fi
# SSH needs addresses that belong to this app only. The IPv4 one has a monthly price.
IPS=$(fly ips list --app "$APP")
grep -q 'v6' <<<"$IPS" || fly ips allocate-v6 --app "$APP"
grep 'v4' <<<"$IPS" | grep -qv shared || fly ips allocate-v4 --app "$APP" --yes

fly deploy --app "$APP" --config fly.toml --primary-region "$REGION" --ha=false --remote-only

echo "--- TLS certificate"
curl -sS --retry 10 --retry-all-errors --retry-delay 3 -o /dev/null \
  -w 'https: status %{http_code}, certificate check %{ssl_verify_result} (0 is valid)\n' "https://$APP.fly.dev/healthz"
curl -sS -o /dev/null -w 'http: status %{http_code}, goes to %{redirect_url}\n' "http://$APP.fly.dev/"
echo "--- SSH key exchange"
ssh -v -T -o StrictHostKeyChecking=accept-new -o PubkeyAuthentication=no -o PasswordAuthentication=no \
  "login@$APP.fly.dev" </dev/null 2>&1 | grep -E 'kex: algorithm|Server host key'
echo "--- Ready"
echo "Web:      https://$APP.fly.dev"
echo "SSH:      ssh wizard@$APP.fly.dev"
echo "MCP:      https://$APP.fly.dev/mcp"
[ ! -e "$PW" ] || echo "Password: in $PW"
