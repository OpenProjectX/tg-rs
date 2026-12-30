#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export DATABASE_URL TG_MASTER_KEY TG_LOCAL_ONLY=1
password=$(openssl rand -hex 24)
cid=$(docker run --rm -d -p 127.0.0.1::5432 -e POSTGRES_PASSWORD="$password" postgres:18-alpine)
trap 'docker stop "$cid" >/dev/null' EXIT
DATABASE_URL="postgres://postgres:$password@$(docker port "$cid" 5432/tcp)/postgres"
TG_MASTER_KEY=$(openssl rand -hex 32)
for i in {1..60}; do
    if docker exec "$cid" pg_isready -q -h 127.0.0.1 -U postgres; then break; fi
    sleep 0.3
done
"${TG_BIN:-target/debug/tg-rs}" migrate
runtime_password=$(openssl rand -hex 24)
docker exec -i "$cid" psql -U postgres -v ON_ERROR_STOP=1 <<SQL
CREATE ROLE tg_runtime LOGIN PASSWORD '$runtime_password';
SQL
docker exec -i "$cid" psql -U postgres -v ON_ERROR_STOP=1 <deploy/grants.sql
export TG_OPERATOR_URL="$DATABASE_URL"
DATABASE_URL="postgres://tg_runtime:$runtime_password@$(docker port "$cid" 5432/tcp)/postgres"
PYTHONPATH=client python3 tests/e2e.py
PYTHONPATH=client python3 tests/actions.py
PYTHONPATH=client python3 tests/registration.py
PYTHONPATH=client python3 tests/burst.py
PYTHONPATH=client python3 tests/rolling.py
TG_TEST_POSTGRES="$cid" PYTHONPATH=client python3 tests/profiles.py
if [[ -n "${NTFY_BIN:-}" ]]; then
    PYTHONPATH=client python3 tests/ntfy.py
fi
TG_TEST_POSTGRES="$cid" PYTHONPATH=client python3 tests/bots.py
PYTHONPATH=client python3 tests/bot_sdk.py
