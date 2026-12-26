#!/bin/bash
# Start both servers on fresh copies of LambdaCore.
# usage: restart.sh ORACLE_DIR CORE_DB
set -e
pkill -f 'moo -l /tmp/oracle.log' || true
pkill -f 'telnet 127.0.0.1:7791' || true
sleep 1
rm -rf /tmp/diff && mkdir /tmp/diff
cp "$2" /tmp/diff/old.db; cp "$2" /tmp/diff/new.db
"$1/moo" -l /tmp/oracle.log /tmp/diff/old.db /tmp/diff/old.out.db 7790 >/dev/null 2>&1 &
"$(dirname "$0")/../../target/release/ferromoo" serve --db /tmp/diff/new.db --int32 --classic-crypt \
  --ssh off --web off --telnet 127.0.0.1:7791 >/tmp/diff/new.log 2>&1 &
sleep 2
