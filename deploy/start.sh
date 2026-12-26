#!/bin/sh
# Make the world on the first start, then run the server.
set -e
DB=/data/world.db
if [ ! -e "$DB" ]; then
  # A random password would only be in the logs, so ask for one.
  : "${MOO_WIZARD_PASSWORD:?set this secret before the first start}"
  ferromoo init --core "${MOO_CORE:-/usr/share/ferromoo/LambdaCore.db}" --db "$DB"
fi
unset MOO_WIZARD_PASSWORD
[ -z "$FLY_APP_NAME" ] || set -- "$@" --host "$FLY_APP_NAME.fly.dev"
exec ferromoo serve --db "$DB" --web 0.0.0.0:8080 --ssh 0.0.0.0:2222 "$@" $MOO_ARGS
