"""Real ntfy + 2 tg-rs replicas against the disposable DB provided by tests/run.sh."""

from contextlib import ExitStack
import json
import os
import secrets
import socket
import struct
import subprocess
import tempfile
import time
from pathlib import Path
from telethon.tl.tlobject import TLObject
from chat import BinaryReader
from e2e import BIN, node
from tck import api, web


def register(url, device, op, **kwargs):
    data = json.dumps(dict(op=op, **kwargs))
    body = struct.pack("<I", 0x70B9DC01) + TLObject.serialize_bytes(data)
    reply = api(url, "rpc", device, raw=body)
    assert json.loads(BinaryReader(reply).tgread_object().data)["ok"]


def main():
    with ExitStack() as stack:
        folder = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = str(sock.getsockname()[1])
        binary = str(Path(os.environ["NTFY_BIN"]).resolve())
        subprocess.run(
            [Path("deploy/host/ntfy-config").resolve()],
            cwd=folder,
            env=dict(
                os.environ, NTFY_PORT=port, NTFY_BIN=binary, NTFY_STATE=str(folder)
            ),
            check=True,
        )
        env = dict(
            line.split("=", 1)
            for line in (folder / "ntfy.env").read_text().splitlines()
        )
        broker = stack.enter_context(
            subprocess.Popen([binary, "serve", "--config", str(folder / "ntfy.yml")])
        )
        stack.callback(broker.terminate)
        for _ in range(100):
            try:
                with socket.create_connection(("127.0.0.1", int(port)), timeout=1):
                    break
            except OSError:
                time.sleep(0.05)
        assert web.post(
            env["TG_NTFY_URL"] + "/work-test", data=b"sync", timeout=4
        ).status_code in (401, 403)
        one, _ = stack.enter_context(node(**env))
        two, _ = stack.enter_context(node(**env))

        def issue():
            return json.loads(
                subprocess.check_output([BIN, "issue-local", secrets.token_hex(10)])
            )

        alice, bob, eve = issue(), issue(), issue()
        path = "/v1/push/ntfy"

        def subscribe(d):
            return web.get(
                two + path,
                headers={"Authorization": "Bearer " + d["api_token"]},
                stream=True,
                timeout=32,
            )

        assert web.get(one + path, timeout=3).status_code == 401
        assert subscribe(eve).status_code == 400
        register(one, bob, "push", token="f" * 50)
        assert subscribe(bob).status_code == 400
        register(one, bob, "ntfy")
        stream = stack.enter_context(subscribe(bob))
        assert stream.status_code == 200, stream.status_code
        lines = stream.iter_lines(chunk_size=1)
        assert next(lines) == b"open"
        register(one, bob, "ntfy")
        api(
            one,
            "chats/" + str(eve["user_id"]),
            alice,
            dict(body="unrelated", random_id=11),
        )
        api(
            one,
            "chats/" + str(bob["user_id"]),
            alice,
            dict(body="private", random_id=12),
        )
        assert next(lines) == b"sync"
        room = api(
            one,
            "rooms",
            alice,
            dict(title="team", broadcast=False, members=[bob["user_id"]]),
        )["peer"]
        api(one, "chats/" + str(room), alice, dict(body="group", random_id=13))
        assert next(lines) == b"sync"
        register(one, bob, "push", token="g" * 50)
        assert subscribe(bob).status_code == 400
        assert next(lines, None) is None
        register(one, bob, "ntfy")
        stream = stack.enter_context(subscribe(bob))
        lines = stream.iter_lines(chunk_size=1)
        assert next(lines) == b"open"
        api(one, "logout", bob, {})
        assert subscribe(bob).status_code == 401
        assert next(lines) == b"revoked"
        print(
            "PASS private ntfy wakeups, cross-node DMs, groups, FCM switching, logout"
        )


if __name__ == "__main__":
    main()
