"""Live compatibility kit. Both native helpers seal and open the same RPCs."""

import hashlib
import struct
import subprocess
import time
from containers import services
from e2e import node
from chat import f, t, Client, BinaryReader
import requests

web = requests.Session()
web.trust_env = False


def api(url, path, device=None, data=None, status=200, raw=None):
    headers = {} if not device else {"Authorization": "Bearer " + device["api_token"]}
    r = web.request(
        "POST" if data is not None or raw is not None else "GET",
        url + "/v1/" + path,
        headers=headers,
        json=data,
        data=raw,
        timeout=12,
    )
    assert r.status_code == status, (
        path,
        r.status_code,
        r.text[:80] if status == 200 else "",
    )
    if status == 200:
        return r.json() if "json" in r.headers.get("Content-Type", "") else r.content


def enroll(url, token):
    r = web.post(
        url + "/v1/session",
        headers={"Authorization": "Bearer " + token, "X-TG-Layer": "233"},
        timeout=10,
    )
    assert r.ok, r.status_code
    return r.json()


def transport(url, d, helper, recipient):
    import socket
    port = web.get(url + "/.well-known/openprojectx", timeout=5).json()["protocol"]["enrolled_tcp_port"]
    sock = socket.create_connection(("127.0.0.1", port), timeout=5)
    sock.sendall(bytes.fromhex("eeeeeeee"))
    stream = sock.makefile("rb")
    key = bytes.fromhex(d["auth_key"])
    prefix = (
        key
        + hashlib.sha1(key).digest()[-8:]
        + struct.pack("<qq", d["salt"], d["session_id"])
    )

    def run(mode, body):
        return subprocess.check_output([helper, mode], input=prefix + body)

    state = bytes(f.updates.GetStateRequest())
    if "grammers" in helper:
        assert state == run("state", b"")
    peer = t.InputPeerUser(recipient, 0)
    send = bytes(f.messages.SendMessageRequest(peer, helper, random_id=999))
    queries = [
        (state, t.updates.State),
        (bytes(f.contacts.SearchRequest("bob", 10)), t.contacts.Found),
        (send, t.UpdateShortSentMessage),
        (send, t.UpdateShortSentMessage),
        (
            bytes(f.messages.GetHistoryRequest(peer, 0, None, 0, 50, 0, 0, 0)),
            t.messages.Messages,
        ),
    ]
    responses = []
    for i, (req, expected) in enumerate(queries):
        mid = (time.time_ns() * (1 << 32) // 10**9) & ~3
        frame = run("seal", struct.pack("<qii", mid, 2 * i + 1, len(req)) + req)
        if i < 2:
            res = web.post(url + "/api", data=frame, timeout=5)
            assert res.ok, res.status_code
            reply = res.content
        else:
            sock.sendall(struct.pack("<I", len(frame)) + frame)
            size, = struct.unpack("<I", stream.read(4))
            assert 72 <= size <= 8*1024*1024
            reply = stream.read(size)
        body = run("open", reply)
        _, seq, n, tag, ref = struct.unpack_from("<qiiIq", body)
        assert (seq, n, tag, ref) == (2 * i + 1, len(body) - 16, 0xF35C6D01, mid)
        obj = BinaryReader(body[28:]).tgread_object()
        assert isinstance(obj, expected)
        responses.append(obj)
        assert web.post(url + "/api", data=frame, timeout=5).status_code == 401
    for ping in [struct.pack("<Iq",0x7abe77ec,71),struct.pack("<Iqi",0xf3427b8c,72,60)]:
        mid=(time.time_ns()*(1<<32)//10**9)&~3
        frame=run("seal",struct.pack("<qii",mid,2*len(queries),len(ping))+ping)
        sock.sendall(struct.pack("<I",len(frame))+frame)
        size,=struct.unpack("<I",stream.read(4))
        body=run("open",stream.read(size))
        _,seq,n,tag,ref,pid=struct.unpack("<qiiIqq",body)
        assert (seq,n,tag,ref,pid)==(2*len(queries),20,0x347773c5,mid,struct.unpack_from("<q",ping,4)[0])
    stream.close()
    sock.close()
    assert responses[2].id == responses[3].id == responses[4].messages[0].id
    assert responses[4].messages[0].message == helper
    assert sum(m.message == helper for m in responses[4].messages) == 1
    print("PASS native wire interoperability", helper)


def main():
    with services() as (env, token), node(TG_TCP_BIND="127.0.0.1:0", **env) as (one, _), node(TG_TCP_BIND="127.0.0.1:0", **env) as (two, _):
        assert api(one, "config")["issuer"] == env["TG_ISSUER"]
        a, b, e = [enroll(one, token(name)) for name in ("alice", "bob", "eve")]
        print("PASS Keycloak introspection and PostgreSQL provisioning")
        a_id, b_id = a["user_id"], b["user_id"]
        # Android layer 237 sends a folder flag and the older getDifference layout.
        dialogs_req = struct.pack("<7Iq", 0xa0f4cb4f, 2, 0, 0, 0, 0x7f3b18ea, 20, 0)
        api(one, "rpc", raw=dialogs_req, status=401)
        self_req = struct.pack("<5I", 0xe470bcfd, 0x1cb5c415, 1, 0xfcaafeb7, 0x7da07ec9)
        info = api(two, "rpc", a, raw=self_req)
        assert struct.unpack_from("<I", info)[0] == 0xa749f3e5
        assert struct.unpack_from("<qi", info, 28) == (a_id, 0)
        assert api(two, "rpc", a, raw=self_req[:-1])[:4] == struct.pack("<I", 0x2144ca19)
        mark_self = struct.pack("<IIi", 0x0e306d3a, 0x7da07ec9, -1)
        assert api(one, "rpc", a, raw=mark_self) == struct.pack("<III", 0x84d19185, 0, 0)
        pins = api(two, "rpc", a, raw=struct.pack("<II", 0xd6b94df2, 0))
        assert pins[:8] == struct.pack("<II", 0xa749f3e5, 0)
        assert pins[8:40] == struct.pack("<II", 0x1cb5c415, 0) * 4
        filters = api(two, "rpc", a, raw=struct.pack("<I", 0xefd48c89))
        assert filters == struct.pack("<5I", 0x2ad93719, 0, 0x1cb5c415, 1, 0x363293ae)
        response = api(one, "rpc", a, raw=dialogs_req)
        assert struct.unpack_from("<5I", response) == (0x2dfdd993, 0, 0x1cb5c415, 1, 0xfc89f7f3)
        assert struct.unpack_from("<q", response, 28)[0] == a_id
        state = api(two, "rpc", a, raw=struct.pack("<I", 0xedd4882a))
        assert struct.unpack_from("<II", state) == (0xa56c2a3e, 0)
        diff = struct.pack("<6I", 0x25939651, 1, 0, 1000, 1, 0)
        assert struct.unpack_from("<I", api(one, "rpc", a, raw=diff))[0] == 0x5d75a138
        assert struct.unpack_from("<I", api(one, "rpc", a, raw=b"bad"))[0] == 0x2144ca19
        print("PASS authenticated Android TL transport, empty self dialog and initial state")
        initial = api(two, "dialogs", a)["dialogs"]
        assert len(initial) == 3 and initial[0]["kind"] == "saved"
        assert initial[0]["peer"] == a_id and initial[0]["last"] == 0
        file = api(one, "files?name=test.txt", a, raw=b"confidential")["file_id"]
        api(one, "files/" + file, e, status=401)
        for broadcast in [True, False]:
            peer = api(
                one,
                "rooms",
                a,
                dict(title="Engineering", members=[b_id], broadcast=broadcast),
            )["peer"]
            if not broadcast:
                def empty_group_info(device):
                    return api(one, "rpc", device, raw=struct.pack(
                        "<IIiIIq", 0xe470bcfd, 0x1cb5c415, 1, 0xfcaafeb7, 0x35a95cb9, -peer))
                assert struct.unpack_from("<I", empty_group_info(e))[0] == 0x2144ca19
                assert struct.unpack_from("<I", empty_group_info(b))[0] == 0xa749f3e5
            path = "chats/" + str(peer)
            msg = dict(random_id=peer, body="document", file_id=file)
            assert api(one, path, a, msg) == api(two, path, a, msg)
            assert api(two, path, b)["messages"][0]["body"] == "document"
            def dialog(user):
                return next((d for d in api(two, "dialogs", user)["dialogs"] if d["peer"] == peer), None)
            assert dialog(e) is None
            assert dialog(a)["unread"] == 0
            row = dialog(b)
            assert row["preview"] == "document" and row["sender"] == a_id
            assert row["unread"] == 1 and row["sent_at"] > 0
            api(one, path, e, status=401)
            api(two, path, e, dict(body="no", random_id=1), 401)
            api(
                two,
                path,
                b,
                dict(body="reply", random_id=peer),
                401 if broadcast else 200,
            )
            api(two, path + "/read", b, dict(through=1))
            assert api(two, "files/" + file, b) == b"confidential"
            api(one, "files/" + file, e, status=401)
        from telethon.tl.tlobject import TLObject
        import json
        def work(device, op, **args):
            body = struct.pack("<I",0x70b9dc01) + TLObject.serialize_bytes(json.dumps(dict(op=op,**args)))
            return json.loads(BinaryReader(api(one,"rpc",device,raw=body)).tgread_object().data)
        assert work(a,"capabilities")["create_groups"]
        assert work(b,"files",peer=peer)["items"][0]["id"] == file
        assert not work(e,"files",peer=peer)["items"]
        assert struct.unpack("<i",api(two,"rpc",a,raw=struct.pack("<Ii",0x70b9dc02,0)))[0]>0
        assert work(b,"push",token="test-registration-"+"a"*40)["ok"]
        thumb = api(one, "files?name=preview.jpg",a,raw=b"thumbnail")["file_id"]
        compose = "files?name=large.jpg&compose=true"
        manifest = dict(parts=[file,thumb],thumbnail=thumb)
        api(one,compose,e,manifest,status=400)
        composite = api(two,compose,a,manifest)["file_id"]
        api(one,compose,a,dict(parts=[composite]),status=400)
        api(one,"files/"+composite+"?part=0",b,status=401)
        api(one,"chats/"+str(peer),a,dict(file_id=composite,random_id=827412,body="image"))
        url="files/"+composite
        assert api(two,url+"?part=0",b)==b"confidential"
        assert api(one,url+"?part=1",b)==b"thumbnail"
        assert api(one,url+"?preview=true",b)==b"thumbnail"
        api(one,url+"?part=2",b,status=400)
        api(one,url+"?preview=true",e,status=401)
        api(one,"files/"+thumb,b,status=401)
        assert work(b,"files",peer=peer)["items"][0]["parts"]==2
        api(two,"chats/"+str(peer)+"/read",b,dict(through=3))
        print("PASS composite attachment ACLs and chunk retries")
        print("PASS group and channel permissions, work RPC, notification hints and MinIO attachment ACLs")
        msg = dict(random_id=111, body="hello", file_id=file)
        sender_id = api(one, "chats/" + str(b_id), a, msg)["id"]
        receiver_id = api(two, "chats/" + str(a_id), b)["messages"][-1]["id"]
        assert sender_id > 1 and receiver_id > 1  # group deliveries share the timeline
        api(two, "chats/" + str(a_id) + "/read", b, dict(through=receiver_id))
        assert api(one, "chats/" + str(b_id), a)["messages"][0]["seen"]
        row = next(d for d in api(one, "dialogs", b)["dialogs"] if d["peer"] == a_id)
        assert row["preview"] == "hello" and row["unread"] == 0 and row["sent_at"] > 0
        api(two, "logout", e, {})
        api(one, "dialogs", e, status=401)
        api(one, "rpc", e, raw=dialogs_req, status=401)
        aa = Client(two, enroll(one, token("alice")))
        bb = Client(one, enroll(two, token("bob")))
        init = f.InitConnectionRequest(
            1, "TCK", "test", "1", "en", "", "en", f.help.GetConfigRequest()
        )
        assert aa.call(f.InvokeWithLayerRequest(233, init)).message_length_max == 4096
        assert len(aa.call(f.contacts.GetContactsRequest(0)).contacts) == 2
        assert aa.changes(sender_id).other_updates[0].max_id == sender_id
        assert bb.changes(receiver_id).other_updates[0].max_id == receiver_id
        ack = aa.send(b_id, "native receipt", 777)
        dialogs = bb.call(
            f.messages.GetDialogsRequest(None, 0, t.InputPeerEmpty(), 20, 0)
        )
        assert dialogs.dialogs[0].unread_count == 1
        assert bb.call(f.updates.GetStateRequest()).unread_count == 1
        read = f.messages.ReadHistoryRequest(
            t.InputPeerUser(a_id, 0), dialogs.dialogs[0].top_message
        )
        assert bb.call(read).pts_count == 1 and bb.call(read).pts_count == 0
        assert bb.call(f.updates.GetStateRequest()).unread_count == 0
        assert aa.changes(ack.pts).other_updates[0].max_id == ack.id
        transport(one, a, "target/tck/td", b_id)
        transport(two, b, "target/tck/debug/grammers-tck", a_id)
        assert aa.history(b_id).messages[0].message == "target/tck/debug/grammers-tck"
        saved = "chats/" + str(a_id)
        private = api(one, "files?name=private.txt", a, raw=b"private")["file_id"]
        note = dict(body="only me", random_id=1934, file_id=private)
        before = aa.call(f.updates.GetStateRequest())
        first = api(one, saved, a, note)
        assert api(two, saved, a, note) == first
        assert first["id"] == before.pts + 1
        assert api(one, saved + "/read", a, dict(through=first["id"]))["pts_count"] == 0
        assert api(two, saved, a)["messages"][0]["seen"]
        assert all(m["body"] != "only me" for m in api(two, saved, b)["messages"])
        api(two, "files/" + private, b, status=401)
        peer_self = t.InputPeerSelf()
        ack = aa.call(f.messages.SendMessageRequest(peer_self, "from wire", random_id=1935))
        assert ack.pts == first["id"] + 1
        info = api(two, "rpc", a, raw=self_req)
        assert struct.unpack_from("<qi", info, 28) == (a_id, ack.id)
        history = aa.call(f.messages.GetHistoryRequest(peer_self, 0, None, 0, 20, 0, 0, 0))
        assert [m.message for m in history.messages] == ["from wire", "only me"]
        assert aa.call(f.messages.ReadHistoryRequest(peer_self, ack.id)).pts_count == 0
        assert aa.call(f.updates.GetStateRequest()).unread_count == before.unread_count
        row = next(d for d in api(two, "dialogs", a)["dialogs"] if d["kind"] == "saved")
        assert row["preview"] == "from wire" and row["unread"] == 0
        print("PASS private Saved Messages across HTTPS and MTProto")
        assert b"tg_requests_total" in web.get(one + "/metrics", timeout=5).content
        print(
            "PASS initialization, contacts, dialogs, read updates and cross-node logout"
        )


if __name__ == "__main__":
    main()
