#!/bin/sh
set -eu
apk add --no-cache openssl >/dev/null
umask 022
test -f /secrets/signing.pem || openssl genpkey -algorithm Ed25519 -out /secrets/signing.pem
test -f /secrets/rotate.key || openssl rand -hex 32 > /secrets/rotate.key
test -f /secrets/pandemic.credential || openssl rand -hex 32 > /secrets/pandemic.credential
test -f /secrets/stratego.credential || openssl rand -hex 32 > /secrets/stratego.credential
chmod 0444 /secrets/signing.pem /secrets/rotate.key /secrets/pandemic.credential /secrets/stratego.credential
cat > /secrets/games.json <<'JSON'
[
 {"id":"pandemic","display_name":"Pandemic","url":"https://games.localhost/pandemic","credential_file":"/secrets/pandemic.credential"},
 {"id":"stratego","display_name":"Stratego","url":"https://games.localhost/stratego","credential_file":"/secrets/stratego.credential"}
]
JSON
