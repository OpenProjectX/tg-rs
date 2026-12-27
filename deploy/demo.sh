#!/usr/bin/env bash
# Sourced credentials stay private to this process and the commands below.
set -euo pipefail
cd "$(dirname "$0")/.."
export DATABASE_URL TG_MASTER_KEY TG_LOCAL_ONLY=1 TG_BIND=127.0.0.1:8080
export TG_BIN="${TG_BIN:-target/debug/tg-rs}"
[[ -x "$TG_BIN" ]] || { echo "Build with cargo build --locked first"; exit 1; }
python3 -c 'import telethon'
password=$(openssl rand -hex 24)
cid=$(docker run --rm -d -p 127.0.0.1::5432 -e POSTGRES_PASSWORD="$password" postgres:17-alpine)
cleanup() {
    if [[ -n "${pid:-}" ]]; then kill "$pid" 2>/dev/null || true; fi
    docker stop "$cid" >/dev/null
}
trap cleanup EXIT
DATABASE_URL="postgres://postgres:$password@$(docker port "$cid" 5432/tcp)/postgres"
TG_MASTER_KEY=$(openssl rand -hex 32)
for i in {1..60}; do
    if docker exec "$cid" pg_isready -q -h 127.0.0.1 -U postgres; then break; fi
    sleep 0.3
done
"$TG_BIN" migrate
"$TG_BIN" serve &
pid=$!
for i in {1..60}; do
    kill -0 "$pid"
    if curl --silent --fail "http://$TG_BIND/ready"; then break; fi
    sleep 0.2
done
kill -0 "$pid"
curl --fail --silent "http://$TG_BIND/ready"
PYTHONPATH=client python3 - <<'PY'
from chat import Client, request
import json,os,subprocess
def issue(name):
    data = subprocess.check_output([os.environ['TG_BIN'],'issue-local',name])
    return Client('http://127.0.0.1:8080', json.loads(data))
alice, bob = issue('Alice'), issue('Bob')
bob.send(alice.me, 'Welcome, Alice!', 1)
print(f"Try sync, find Bob, send {bob.me} hello, history {bob.me}, quit")
PY
python3 client/chat.py --local Alice
