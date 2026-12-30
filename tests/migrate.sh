#!/bin/bash
# Upgrade an owner-created v15 via the staged plan twice and validate with SQLx.
set -euo pipefail
password=$(openssl rand -hex 24)
cid=$(docker run --rm -d -p 127.0.0.1::5432 -e POSTGRES_PASSWORD="$password" postgres:18-alpine)
trap 'docker stop "$cid" >/dev/null' EXIT
for i in {1..60}; do
  if docker exec "$cid" pg_isready -q -h 127.0.0.1 -U postgres; then break; fi
  sleep .3
done
docker exec -i "$cid" psql -U postgres -X -v ON_ERROR_STOP=1 <<SQL
CREATE ROLE tg_owner LOGIN PASSWORD '$password';
CREATE ROLE tg_runtime;
CREATE DATABASE tg OWNER tg_owner;
SQL
owner=(docker exec -i "$cid" psql -U tg_owner -X -1 -v ON_ERROR_STOP=1 -d tg)
{
    echo 'CREATE TABLE _sqlx_migrations(version bigint PRIMARY KEY,description text,installed_on timestamptz default now(),success boolean,checksum bytea,execution_time bigint);'
    for path in migrations/*.sql; do
        name=${path##*/}
        v=$((10#${name:0:4}))
        if ((v>=16)); then break; fi
        cat "$path"
        printf "\nINSERT INTO _sqlx_migrations(version,success,checksum) VALUES(%d,true,decode('%s','hex'));\n" "$v" "$(sha384sum "$path"|cut -d' ' -f1)"
    done
} | "${owner[@]}"
for i in 1 2; do deploy/host/reviewed-migration | "${owner[@]}"; done
DATABASE_URL="postgres://tg_owner:$password@$(docker port "$cid" 5432/tcp)/tg" "${TG_BIN:-target/debug/tg-rs}" migrate
echo 'PASS reviewed owner upgrade and SQLx checksum compatibility'
