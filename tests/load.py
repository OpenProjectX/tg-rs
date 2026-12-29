"""Paced MTProto fan-in with end-to-end cursor and content checks."""

import os
import secrets
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from containers import container, port
from recovery import ready
from e2e import BIN, device, node


def run():
    count = int(os.getenv("TG_SENDERS", "12"))
    seconds = int(os.getenv("TG_SECONDS", "65"))
    if not (1 <= seconds <= 780 and 1 <= count <= 128):
        raise ValueError("test must fit the device lifetime and node limits")
    with ExitStack() as stack:
        password = secrets.token_hex(24)
        db = stack.enter_context(
            container("postgres:18-alpine", 5432).with_env(
                "POSTGRES_PASSWORD", password
            )
        )
        ready(db)
        os.environ.update(
            DATABASE_URL=f"postgres://postgres:{password}@127.0.0.1:{port(db, 5432)}/postgres",
            TG_MASTER_KEY=secrets.token_hex(32),
            TG_LOCAL_ONLY="1",
        )
        subprocess.run([BIN, "migrate"], check=True)
        nodes = [stack.enter_context(node())[0] for _ in range(2)]
        receiver = device(nodes[0], "receiver")
        clients = [device(nodes[i % 2], f"sender{i}") for i in range(count)]
        start = time.monotonic()

        def producer(client):
            samples = []
            while time.monotonic() - start < seconds:
                now = time.monotonic()
                seq = len(samples) + 1
                assert client.send(receiver.me, f"{client.me}/{seq}", seq).id == seq
                samples.append((time.monotonic() - now) * 1000)
                time.sleep(max(0, now + 1.05 - time.monotonic()))
            return samples

        with ThreadPoolExecutor(count) as pool:
            results = list(pool.map(producer, clients))
        elapsed = time.monotonic() - start
        samples = sorted(x for batch in results for x in batch)
        messages = []
        while len(messages) < len(samples):
            page = receiver.changes(len(messages)).new_messages
            assert page
            messages.extend(page)
        assert [m.id for m in messages] == list(range(1, len(samples) + 1))
        assert {m.message for m in messages} == {
            f"{c.me}/{i + 1}"
            for c, batch in zip(clients, results)
            for i in range(len(batch))
        }
        print(
            f"PASS {count} senders {len(samples)} messages {elapsed:.1f}s",
            *(
                f"p{p}={samples[(len(samples) - 1) * p // 100]:.2f}ms"
                for p in (50, 95, 99)
            ),
        )


if __name__ == "__main__":
    run()
