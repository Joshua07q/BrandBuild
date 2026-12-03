#!/usr/bin/env bash
# Local-only verification backend: documented dev DB, local mail sink, fixed port.
# No secrets live in this file: the JWT secret is generated per run unless you
# export one yourself, and the DB credentials are the docker-compose dev defaults.
set -eu
cd "$(dirname "$0")"
export DATABASE_URL="${DATABASE_URL:-postgres://brandbuild:brandbuild@127.0.0.1:5432/brandbuild}"
# Must be at least 32 bytes: jwt_secret() refuses anything shorter.
if [ -z "${JWT_SECRET:-}" ]; then
  JWT_SECRET="$(head -c 48 /dev/urandom | base64 | tr -d '\n')"
  export JWT_SECRET
fi
export AUTH_DEV_MAIL_DIR="${AUTH_DEV_MAIL_DIR:-$PWD/.dev-mail}"
export PORT="${PORT:-3000}"
exec ./target/debug/brandbuild-backend
