"""Bot API, two serving nodes, a TLS webhook and real MTProto client sessions."""

import json
import os
import ssl
import struct
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

import requests
from chat import f, t
from e2e import BIN, device, node
from telethon.tl.tlobject import TLObject


def sql(query):
    return (
        subprocess.check_output(
            [
                "docker",
                "exec",
                os.environ["TG_TEST_POSTGRES"],
                "psql",
                "-XAt",
                "-U",
                "postgres",
                "-v",
                "ON_ERROR_STOP=1",
                "-c",
                query,
            ]
        )
        .decode()
        .strip()
    )


def policy(*args):
    env = dict(os.environ, DATABASE_URL=os.environ["TG_OPERATOR_URL"])
    subprocess.run([BIN, "app-policy", *map(str, args)], env=env, check=True)


def apps(c, action="list", bot=0, value=""):
    payload = dict(op="apps", action=action, bot=bot, value=value)
    return json.loads(
        c.call(
            struct.pack("<I", 0x70B9DC01)
            + TLObject.serialize_bytes(json.dumps(payload))
        ).data
    )


events = []


class Hook(BaseHTTPRequestHandler):
    def do_POST(self):
        assert self.headers["X-Telegram-Bot-Api-Secret-Token"] == "secret"
        events.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
        self.send_response(503 if len(events) == 1 else 200)
        self.end_headers()


with tempfile.TemporaryDirectory() as tmp, HTTPServer(("127.0.0.1", 0), Hook) as server:
    key, cert = str(Path(tmp) / "key"), str(Path(tmp) / "cert")
    subprocess.run(
        [
            "openssl",
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-addext",
            "subjectAltName=DNS:localhost,IP:127.0.0.1",
            "-keyout",
            key,
            "-out",
            cert,
        ],
        check=True,
        stderr=subprocess.DEVNULL,
    )
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(cert, key)
    server.socket = ctx.wrap_socket(server.socket, server_side=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    hook = f"https://127.0.0.1:{server.server_port}/hook"
    env = dict(TG_MEDIA_DIR=tmp, SSL_CERT_FILE=cert)
    with node(**env) as (one, _), node(**env) as (two, _):
        admin, alice = device(one, "appadmin"), device(two, "appuser")
        assert not apps(alice)["register"]
        policy("admin", admin.me, "grant")
        registration = apps(admin, "register", value="ReleaseBot")
        bot, token = registration["id"], registration["token"]
        base = f"{one}/bot{token}/"

        def call(method, status=200, **args):
            r = requests.post(base + method, json=args, timeout=6)
            assert r.status_code == status, (method, r.status_code, r.text[:100])
            data = r.json()
            assert data["ok"] == (status == 200)
            return data.get("result")

        assert call("getMe")["is_bot"]
        assert not apps(alice)["items"][0]["installed"]
        call("sendMessage", 403, chat_id=alice.me, text="no consent")
        assert apps(alice, "install", bot)["status"] == "pending"
        assert apps(admin)["items"][0]["user"] == alice.me
        apps(admin, "approve", bot, str(alice.me))
        call("sendMessage", 403, chat_id=alice.me, text="not started")
        alice.send(bot, "/start", 9001)
        alice.send(bot, "/start", 9001)
        updates = call("getUpdates")
        assert len(updates) == 1 and updates[0]["message"]["from"]["id"] == alice.me
        offset = updates[0]["update_id"] + 1
        assert (
            requests.get(
                f"{two}/bot{token}/getUpdates", params={"offset": offset}, timeout=5
            ).json()["result"]
            == []
        )
        keyboard = {"inline_keyboard": [[{"text": "Start", "callback_data": "run"}]]}
        post = call(
            "sendMessage", chat_id=alice.me, text="Ready?", reply_markup=keyboard
        )
        history = alice.history(bot)
        assert any(u.bot and u.id == bot for u in history.users)
        msg = history.messages[0]
        assert msg.reply_markup.rows[0].buttons[0].text == "Start"
        alice.call(
            f.messages.GetBotCallbackAnswerRequest(
                t.InputPeerUser(bot, 0), msg.id, data=b"run"
            )
        )
        update = call("getUpdates")[0]
        q = update["callback_query"]
        assert q["data"] == "run" and q["message"]["message_id"] == post["message_id"]
        call("answerCallbackQuery", callback_query_id=q["id"])
        call("answerCallbackQuery", 400, callback_query_id=q["id"])
        call(
            "editMessageText",
            chat_id=alice.me,
            message_id=post["message_id"],
            text="Done",
        )
        assert alice.history(bot).messages[0].message == "Done"
        call("getUpdates", offset=update["update_id"] + 1)
        policy("scopes", bot, "approval", "files", "reply")
        r = requests.post(
            base + "sendDocument",
            data={"chat_id": alice.me},
            files={"document": ("file.txt", b"hello")},
            timeout=5,
        )
        assert r.status_code == 200, r.text[:100]
        fid = r.json()["result"]["document"]["file_id"]
        assert call("getFile", file_id=fid)["file_path"] == fid
        assert (
            requests.get(f"{two}/file/bot{token}/{fid}", timeout=5).content == b"hello"
        )
        call("setWebhook", 403, url=hook)
        policy("allow-webhook", bot, hook)
        call("setWebhook", url=hook, secret_token="secret")
        call("getUpdates", 409)
        alice.send(bot, "build", 9002)
        for _ in range(80):
            if len(events) == 2 and not call("getWebhookInfo")["pending_update_count"]:
                break
            time.sleep(0.15)
        assert len(events) == 2 and events[0] == events[1], len(events)
        call("deleteWebhook")
        apps(alice, "stop", bot)
        call("sendMessage", 403, chat_id=alice.me, text="stopped")
        call("getFile", 403, file_id=fid)
        policy("group", bot, "auto", "cn=testing,dc=example")
        assert not apps(alice)["items"]
        sql(f"INSERT INTO app_groups VALUES({admin.me},'cn=testing,dc=example')")
        policy("scopes", bot, "approval", "files", "proactive")
        call("sendMessage", chat_id=admin.me, text="Approved announcement")
        sql(f"DELETE FROM app_groups WHERE account={admin.me}")
        call("sendMessage", 403, chat_id=admin.me, text="Former member")
        policy("unrestrict", bot)
        apps(admin, "rotate", bot)
        call("getMe", 401)
        assert int(sql(f"SELECT count(*) FROM bot_audit WHERE bot={bot}")) >= 8
        print(
            "PASS bot lifecycle, scopes, two replicas, HTTP, media, TL keyboards, approvals, retries and revocation"
        )
