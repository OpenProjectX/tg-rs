"""Exercise a stock Telegram client library with only its HTTP base URLs overridden."""

import asyncio
import base64
import json
import os
import struct
import subprocess
import tempfile

import telegram
from chat import Client, f, request, t
from e2e import BIN, node
from telegram import Bot, InlineKeyboardButton, InlineKeyboardMarkup, InputFile
from telegram.error import Forbidden
from telethon.tl.tlobject import TLObject


def work(c, action, **args):
    payload = json.dumps(dict(op="apps", action=action, **args))
    return json.loads(
        c.call(struct.pack("<I", 0x70B9DC01) + TLObject.serialize_bytes(payload)).data
    )


async def use(url, a):
    r = work(a, "register", value="MonitorBot")
    bot = r["id"]
    async with Bot(
        r["token"], base_url=url + "/bot", base_file_url=url + "/file/bot"
    ) as b:
        assert b.id == bot and b.username == "monitorbot"
        work(a, "install", bot=bot)
        u = await b.get_updates(
            allowed_updates=["message", "callback_query"], timeout=1
        )
        assert len(u) == 1 and u[0].message.text == "/start"
        with node() as (other, _):
            import requests

            assert (
                requests.get(
                    other + "/bot" + r["token"] + "/getMe", timeout=5
                ).status_code
                == 401
            )
        m = await u[0].message.reply_text(
            "Execute?",
            do_quote=True,
            reply_markup=InlineKeyboardMarkup(
                [[InlineKeyboardButton("Confirm", callback_data="confirm")]]
            ),
        )
        assert m.reply_to_message.message_id == u[0].message.message_id
        info = a.history(bot).messages[0]
        waiting = asyncio.create_task(
            b.get_updates(offset=u[0].update_id + 1, timeout=8)
        )
        await asyncio.sleep(0.25)
        a.call(
            f.messages.GetBotCallbackAnswerRequest(
                t.InputPeerUser(bot, 0), info.id, data=b"confirm"
            )
        )
        # Callback IDs and message IDs are mapped back to the bot inbox.
        q = (await asyncio.wait_for(waiting, 4))[0].callback_query
        assert await q.answer("Done")
        await m.edit_text("Complete")
        png = base64.b64decode(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aR7kAAAAASUVORK5CYII="
        )
        photo = await b.send_photo(
            a.me, InputFile(png, filename="image.png"), caption="Graph"
        )
        assert photo.photo[0].width == 1
        assert await (await photo.photo[0].get_file()).download_as_bytearray() == png
        d = await b.send_document(a.me, InputFile(b"artifact", filename="test.txt"))
        assert (
            await (await d.document.get_file()).download_as_bytearray() == b"artifact"
        )
        work(a, "stop", bot=bot)
        try:
            await b.send_message(a.me, "denied")
            raise AssertionError()
        except Forbidden:
            pass
        print(
            "PASS python-telegram-bot",
            telegram.__version__,
            "poll, reply, callback, edit, photo and document round trips, stop",
        )


with (
    tempfile.TemporaryDirectory() as tmp,
    node(TG_PROFILE="community", TG_MEDIA_DIR=tmp) as (url, _),
):
    env = dict(
        os.environ, DATABASE_URL=os.environ["TG_OPERATOR_URL"], TG_PROFILE="community"
    )
    password = (
        subprocess.check_output([BIN, "invite", "sdkaccount"], env=env).decode().strip()
    )
    body = json.dumps(dict(username="sdkaccount", password=password)).encode()
    a = Client(
        url,
        json.loads(
            request(
                url + "/v1/session/community",
                body,
                {"Content-Type": "application/json", "X-TG-Layer": "233"},
            )
        ),
    )
    asyncio.run(use(url, a))
