"""Both product profiles, encrypted persistent transports and authorization boundaries."""

import json
import os
import socket
import struct
import subprocess
from telethon.tl.tlobject import TLObject
from chat import Client, request, f, t
from e2e import BIN, node, device, denied


def work(client, **payload):
    data = struct.pack("<I", 0x70B9DC01) + TLObject.serialize_bytes(json.dumps(payload))
    return json.loads(client.call(data).data)


def tcp(client, port, short):
    with socket.create_connection(("127.0.0.1", port), timeout=5) as sock:
        sock.sendall(b"\xef" if short else b"\xee" * 4)
        with sock.makefile("rb") as stream:
            for _ in range(3):
                mid, data = client.frame(f.updates.GetStateRequest())
                sock.sendall(
                    (bytes([len(data) // 4]) if short else struct.pack("<I", len(data)))
                    + data
                )
                length = (
                    stream.read(1)[0]
                    if short
                    else int.from_bytes(stream.read(4), "little")
                )
                if short:
                    if length == 127:
                        length = int.from_bytes(stream.read(3), "little")
                    length *= 4
                result = client.state.decrypt_message_data(stream.read(length)).obj
                assert result.req_msg_id == mid and not result.error


with node(TG_PROFILE="community", TG_TCP_BIND="127.0.0.1:0", TG_ROLE="api") as (url, _):
    config = json.loads(request(url + "/.well-known/openprojectx"))
    assert config["profile"] == "community" and not config["capabilities"]["directory"]

    def login(name, password):
        data = json.dumps(dict(username=name, password=password)).encode()
        return Client(
            url,
            json.loads(
                request(
                    url + "/v1/session/community",
                    data,
                    {"Content-Type": "application/json", "X-TG-Layer": "233"},
                )
            ),
        )

    def invite(name):
        env = dict(
            os.environ,
            DATABASE_URL=os.environ["TG_OPERATOR_URL"],
            TG_PROFILE="community",
        )
        password = (
            subprocess.check_output([BIN, "invite", name], env=env).decode().strip()
        )
        return login(name, password)

    a, b = invite("personal_a"), invite("personal_b")
    denied(lambda: login("personal_a", "x" * 48))
    assert not a.call(f.contacts.GetContactsRequest(0)).contacts
    assert not work(a, op="people")["items"]
    assert work(a, op="people", q="@personal_b")["items"][0]["id"] == b.me
    work(a, op="contact", user=b.me, remove=False)
    assert work(a, op="people")["items"][0]["id"] == b.me
    assert a.call(f.contacts.GetContactsRequest(0)).contacts[0].user_id == b.me
    work(a, op="contact", user=b.me, remove=True)
    assert not a.call(f.contacts.GetContactsRequest(0)).contacts
    assert not work(a, op="people")["items"]
    for short in (True, False):
        tcp(a, config["protocol"]["enrolled_tcp_port"], short)
    bot = work(a, op="apps", action="register", value="StatusBot")
    assert work(b, op="apps", action="install", bot=bot["id"])["installed"]
    api = url + "/bot" + bot["token"] + "/"
    assert json.loads(request(api+"getUpdates"))["result"][0]["message"]["text"] == "/start"
    reply = json.loads(request(api+"sendMessage",json.dumps(dict(chat_id=b.me,text="Hello")).encode(),
        {"Content-Type":"application/json"}))
    assert reply["ok"] and b.history(bot["id"]).messages[0].message == "Hello"
    work(b, op="apps", action="stop", bot=bot["id"])
    print("PASS community bot registration, start and private reply")
    a.send(b.me, "hello", 141)
    assert b.history(a.me).messages[0].message == "hello"
    try:
        work(a, op="new_space", title="hidden", members=[b.me])
        raise AssertionError("access to enterprise service")
    except ValueError as e:
        assert "FEATURE_DISABLED" in str(e)
    print(
        "PASS community invitations, contacts, both TCP transports and HTTPS continuity"
    )

with node() as (url, _):
    alice, bob, outsider = [device(url, n) for n in ("team-a", "team-b", "team-c")]
    subprocess.run(
        [
            "docker",
            "exec",
            os.environ["TG_TEST_POSTGRES"],
            "psql",
            "-U",
            "postgres",
            "-c",
            f"UPDATE accounts SET handle='alice' WHERE id={alice.me}",
        ],
        check=True,
    )
    space = work(alice, op="new_space", title="Staff", members=[bob.me])["peer"]
    try:
        work(bob, op="channel", title="hidden", parent=space)
        raise AssertionError("created as non-owner")
    except ValueError as e:
        assert "OWNER_REQUIRED" in str(e)
    channel = work(alice, op="channel", title="Development", parent=space)["peer"]
    assert any(g["parent"] == space for g in work(bob, op="groups")["items"])
    room = t.InputPeerChat(-channel)
    alice.call(f.messages.SendMessageRequest(room, "Topic", random_id=201))
    bob.call(
        f.messages.SendMessageRequest(
            room, "@alice reply", random_id=202, reply_to=t.InputReplyToMessage(1)
        )
    )
    assert work(alice, op="mentions")["items"][0]["peer"] == channel
    assert work(alice, op="threads")["items"][0]["root"] == 1
    assert len(work(alice, op="thread", peer=channel, root=1)["items"]) == 2
    assert not work(outsider, op="thread", peer=channel, root=1)["items"]
    assert not work(outsider, op="mentions")["items"]
    assert work(alice, op="diagnostics")["provider"] == "none"
    print("PASS team owner, channel membership, replies, mentions and isolation")
    def team(client, action, peer=channel, **opts):
        return work(client,op="team",action=action,peer=peer,**opts)
    assert len(team(bob,"members")["items"])==2
    assert team(alice,"threads")["items"][0]["unread"]==1
    assert len(team(alice,"thread",root=1)["items"])==2
    assert team(alice,"threads")["items"][0]["unread"]==0
    team(alice,"unfollow",root=1)
    assert not team(alice,"threads")["items"]
    team(alice,"follow",root=1)
    team(alice,"reply",root=1,user=509,q="in thread")
    assert len(team(alice,"thread",root=1)["items"])==3
    private=team(alice,"private",space,q="leadership")["peer"]
    public=team(alice,"public",space,q="town hall")["peer"]
    assert [x["peer"] for x in team(outsider,"browse")["items"]]==[public]
    team(outsider,"join",user=public)
    team(alice,"promote",space,user=bob.me)
    owned=team(bob,"private",space,q="managed")["peer"]
    assert next(m for m in team(bob,"members",owned)["items"] if m["id"]==alice.me)["role"]=="owner"
    team(bob,"add",space,user=outsider.me)
    team(alice,"add",private,user=outsider.me)
    team(alice,"remove",space,user=outsider.me)
    assert not work(outsider,op="groups")["items"]
    try:
        team(outsider,"members",private)
        raise AssertionError("removed user retained access")
    except ValueError:
        pass
    print("PASS thread unread, subscription, permissions, private and listed channels, cascading removal")

    def admin(*args):
        env = dict(os.environ, DATABASE_URL=os.environ["TG_OPERATOR_URL"])
        return subprocess.check_output([BIN, *args], env=env, text=True)

    admin("group-policy", str(alice.me), "deny")
    assert not work(bob, op="capabilities")["create_groups"]
    admin("group-policy", str(alice.me), "allow")
    device_id = admin("sessions", str(outsider.me)).split()[0]
    admin("revoke-session", str(outsider.me), device_id)
    denied(lambda: outsider.call(f.updates.GetStateRequest()))
    assert work(bob, op="capabilities")["create_groups"]
    print("PASS operator policy and single-session revocation")
