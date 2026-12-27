"""Restore a logical backup into an isolated cluster before reopening traffic."""

from contextlib import ExitStack
import os
import secrets
import subprocess
from containers import container, port
from e2e import BIN, device, denied, node
from recovery import ready, sql


def cluster(stack):
    password = secrets.token_hex(24)
    pg = stack.enter_context(
        container("postgres:17-alpine", 5432).with_env("POSTGRES_PASSWORD", password)
    )
    ready(pg)
    os.environ.update(
        DATABASE_URL=f"postgres://postgres:{password}@127.0.0.1:{port(pg, 5432)}/postgres",
        TG_MASTER_KEY=secrets.token_hex(32),
        TG_LOCAL_ONLY="1",
    )
    return pg


with ExitStack() as stack:
    old = cluster(stack)
    subprocess.run([BIN, "migrate"], check=True)
    with node() as (url, _):
        alice = device(url, "alice")
        bob = device(url, "bob")
        assert alice.send(bob.me, "before backup", 1).id == 1
        backup = subprocess.check_output(
            [
                "docker",
                "exec",
                old.get_wrapped_container().id,
                "pg_dump",
                "-U",
                "postgres",
                "-Fc",
                "postgres",
            ]
        )
        assert alice.send(bob.me, "after backup", 2).id == 2
    fresh = cluster(stack)
    subprocess.run(
        [
            "docker",
            "exec",
            "-i",
            fresh.get_wrapped_container().id,
            "pg_restore",
            "-U",
            "postgres",
            "--exit-on-error",
            "--single-transaction",
            "-d",
            "postgres",
        ],
        input=backup,
        check=True,
    )
    assert sql(fresh, "SELECT count(*) FROM devices") == "2"
    sql(fresh, "DELETE FROM devices")
    subprocess.run([BIN, "migrate"], check=True)
    with node() as (url, _):
        bob.url = url
        denied(lambda: bob.changes(0))
        recovered = device(url, "bob")
        assert recovered.me == bob.me
        assert [m.message for m in recovered.changes(0).new_messages] == [
            "before backup"
        ]
        sender = device(url, "alice")
        assert sender.send(bob.me, "before backup", 1).id == 1
        assert sender.send(bob.me, "new write", 3).id == 2
        assert recovered.changes(1).new_messages[0].message == "new write"
        print(
            "PASS snapshot boundary, session revocation, recovered history, deduplication and new writes"
        )
