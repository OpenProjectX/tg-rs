#!/usr/bin/env bash
# Destructive only to the two disposable databases created by this script.
set -euo pipefail
cd "$(dirname "$0")/.."
export TG_MASTER_KEY TG_LOCAL_ONLY=1 DATABASE_URL TG_STANDBY_URL
TG_MASTER_KEY=$(openssl rand -hex 32)
password=$(openssl rand -hex 24)
net="tg-test-$(openssl rand -hex 6)"
docker network create "$net" >/dev/null
cleanup() {
    for server in "${replica:-}" "${primary:-}"; do
        if [[ -n "$server" ]]; then docker rm -fv "$server" >/dev/null; fi
    done
    docker network rm "$net" >/dev/null
}
trap cleanup EXIT
common=(--network "$net" -p 127.0.0.1::5432 -e POSTGRES_PASSWORD="$password")
primary=$(docker run -d "${common[@]}" --network-alias leader postgres:17-alpine)
ready() {
    for i in {1..100}; do
        if docker exec "$1" pg_isready -q -h 127.0.0.1 -U postgres; then return 0; fi
        sleep 0.2
    done
    return 1
}
ready "$primary"
docker exec -u postgres "$primary" sh -ec 'echo "host replication postgres all scram-sha-256" >> "$PGDATA/pg_hba.conf"; pg_ctl reload'
replica=$(docker run -d "${common[@]}" -u postgres -e PGPASSWORD="$password" postgres:17-alpine sh -ec '
    pg_basebackup -D "$PGDATA" -d "host=leader user=postgres application_name=standby" -R -X stream
    chmod 700 "$PGDATA"
    exec postgres')
ready "$replica"
sql() { docker exec "$primary" psql -U postgres -Atq -c "$1"; }
sql "ALTER SYSTEM SET synchronous_standby_names='FIRST 1 (standby)'"
sql "SELECT pg_reload_conf()"
for i in {1..50}; do
    [[ "$(sql 'SELECT sync_state FROM pg_stat_replication')" == sync ]] && break
    sleep 0.2
done
[[ "$(sql 'SELECT sync_state FROM pg_stat_replication')" == sync ]]
DATABASE_URL="postgres://postgres:$password@$(docker port "$primary" 5432/tcp)/postgres"
TG_STANDBY_URL="postgres://postgres:$password@$(docker port "$replica" 5432/tcp)/postgres"
"${TG_BIN:-target/debug/tg-rs}" migrate
PYTHONPATH=client:tests python3 - "$primary" "$replica" <<'PY'
import os
import subprocess
import sys
from e2e import node, device

with node() as (url, proc):
    sender, receiver = device(url, "sender"), device(url, "receiver")
    assert sender.send(receiver.me, "durable", 101).id == 1
    subprocess.check_call(["docker", "kill", sys.argv[1]])
    subprocess.check_call(["docker", "exec", "-u", "postgres", sys.argv[2], "pg_ctl", "promote", "-w"])
    os.environ["DATABASE_URL"] = os.environ["TG_STANDBY_URL"]
    with node() as (new_url, _):
        sender.url = receiver.url = new_url
        assert sender.send(receiver.me, "durable", 101).id == 1
        assert [m.message for m in receiver.changes(0).new_messages] == ["durable"]
        assert receiver.send(sender.me, "back online", 102).id == 2
        print("PASS synchronous replica retained acknowledged send, device and deduplication state")
PY
