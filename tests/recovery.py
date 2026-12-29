"""Isolated automatic failover exercise. The Docker daemon provides fencing
evidence here. Production uses the database operator, never this harness."""

import asyncio
import os
import secrets
import subprocess
import time
from contextlib import ExitStack
from containers import container, port, wait
from testcontainers.core.network import Network
from e2e import node, device


def execute(pg, *cmd):
    status, output = pg.get_wrapped_container().exec_run(list(cmd), user="postgres")
    if status:
        raise RuntimeError(output.decode()[-400:])
    return output.decode().strip()


def sql(pg, statement):
    return execute(pg, "psql", "-v", "ON_ERROR_STOP=1", "-Atq", "-c", statement)


def ready(pg):
    wait(
        pg,
        lambda: (
            pg.get_wrapped_container()
            .exec_run("pg_isready -U postgres -h 127.0.0.1")
            .exit_code
            == 0
        ),
    )


def setup(stack):
    net = stack.enter_context(Network())
    pw = secrets.token_hex(20)

    def db(name):
        return (
            container("postgres:18-alpine", 5432)
            .with_network(net)
            .with_network_aliases(name)
            .with_env("POSTGRES_PASSWORD", pw)
        )

    leader = stack.enter_context(db("leader"))
    ready(leader)
    execute(
        leader,
        "sh",
        "-ec",
        'echo "host replication postgres all scram-sha-256" >> "$PGDATA/pg_hba.conf"; pg_ctl reload',
    )
    standby = stack.enter_context(
        db("standby")
        .with_kwargs(user="postgres")
        .with_env("PGPASSWORD", pw)
        .with_command(
            [
                "sh",
                "-ec",
                """pg_basebackup -D "$PGDATA" -d "host=leader user=postgres application_name=standby" -R -X stream
chmod 700 "$PGDATA"
exec postgres""",
            ]
        )
    )
    ready(standby)
    sql(leader, "ALTER SYSTEM SET synchronous_standby_names='FIRST 1 (standby)'")
    sql(leader, "SELECT pg_reload_conf()")
    wait(
        leader,
        lambda: sql(leader, "SELECT sync_state FROM pg_stat_replication") == "sync",
    )
    return leader, standby, pw


async def copy(src, dst):
    try:
        while data := await src.read(65536):
            dst.write(data)
            await dst.drain()
    except OSError:
        pass
    finally:
        dst.close()


async def exercise(stack):
    leader, standby, pw = setup(stack)
    writer = int(port(leader, 5432))

    async def proxy(src, dst):
        try:
            upstream, downstream = await asyncio.open_connection("127.0.0.1", writer)
            await asyncio.gather(copy(src, downstream), copy(upstream, dst))
        except OSError:
            dst.close()

    async def monitor():
        nonlocal writer
        old = leader.get_wrapped_container()
        while True:
            await asyncio.to_thread(old.reload)
            if old.status == "exited":
                break
            await asyncio.sleep(0.15)
        # An unreachable or paused container is not proof of fencing.
        assert old.attrs["State"]["Running"] is False
        await asyncio.to_thread(execute, standby, "pg_ctl", "promote", "-w")
        assert sql(standby, "SELECT pg_is_in_recovery()") == "f"
        writer = int(port(standby, 5432))

    async with await asyncio.start_server(proxy, "127.0.0.1", 0) as gateway:
        endpoint = gateway.sockets[0].getsockname()[1]
        os.environ.update(
            DATABASE_URL=f"postgres://postgres:{pw}@127.0.0.1:{endpoint}/postgres",
            TG_MASTER_KEY=secrets.token_hex(32),
            TG_LOCAL_ONLY="1",
        )
        await asyncio.to_thread(
            subprocess.run,
            [os.environ.get("TG_BIN", "target/debug/tg-rs"), "migrate"],
            check=True,
        )
        with ExitStack() as apps:
            try:
                url, proc = await asyncio.to_thread(apps.enter_context, node())
                sender = await asyncio.to_thread(device, url, "sender")
                receiver = await asyncio.to_thread(device, url, "receiver")
                assert (
                    await asyncio.to_thread(sender.send, receiver.me, "durable", 101)
                ).id == 1
                election = asyncio.create_task(monitor())
                start = time.monotonic()
                await asyncio.to_thread(leader.get_wrapped_container().kill)
                await asyncio.wait_for(election, 20)
                for _ in range(20):
                    try:
                        result = await asyncio.to_thread(
                            sender.send, receiver.me, "durable", 101
                        )
                        assert result.id == 1
                        break
                    except OSError:
                        await asyncio.sleep(0.2)
                else:
                    raise AssertionError("writer unavailable")
                assert proc.poll() is None
                diff = await asyncio.to_thread(receiver.changes, 0)
                assert [m.message for m in diff.new_messages] == ["durable"]
                assert (
                    await asyncio.to_thread(
                        receiver.send, sender.me, "back online", 102
                    )
                ).id == 2
                print(
                    f"PASS fenced promotion and endpoint switch with same running process in {time.monotonic() - start:.2f}s"
                )
            finally:
                await asyncio.to_thread(apps.close)


if __name__ == "__main__":
    with ExitStack() as stack:
        asyncio.run(exercise(stack))
