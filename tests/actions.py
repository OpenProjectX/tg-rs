"""Exercise native MTProto methods across devices with different inbox offsets."""
from e2e import node, device
from chat import f, t

with node() as (url, _):
    a = device(url, "editor")
    b = device(url, "reader")
    second = device(url, "editor")
    a.send(a.me, "private note", 901)
    peer = t.InputPeerUser(b.me, 0)
    author = t.InputPeerUser(a.me, 0)
    assert a.send(b.me, "draft", 902).id == 2
    b.call(f.messages.SendMessageRequest(author, "review", random_id=903,
                                         reply_to=t.InputReplyToMessage(1)))
    assert a.history(b.me).messages[0].reply_to.reply_to_msg_id == 2
    try:
        b.call(f.messages.EditMessageRequest(author, 1, message="not mine"))
        raise AssertionError("edited another employee's message")
    except ValueError as e:
        assert "AUTHOR_REQUIRED" in str(e)
    a.call(f.messages.EditMessageRequest(peer, 2, message="Final text"))
    assert a.send(b.me, "draft", 902).id == 2
    assert b.changes(2).other_updates[0].message.message == "Final text"
    b.call(f.messages.SendReactionRequest(author, 1, reaction=[t.ReactionEmoji("👍")]))
    updates = second.changes(3).other_updates
    assert len(updates) == 2 and updates[-1].message.reactions.results[0].count == 1
    result = a.call(f.messages.SearchRequest(peer, "final", t.InputMessagesFilterEmpty(),
                                              None, None, 0, 0, 50, 0, 0, 0))
    assert [m.id for m in result.messages] == [2]
    b.call(f.messages.SendReactionRequest(author, 1, reaction=[]))
    assert a.history(b.me).messages[-1].reactions is None
    print("PASS MTProto reply mapping, edit authorization, search, reactions and device sync")

    import json
    import struct
    from telethon.tl.tlobject import TLObject

    def work(client, **payload):
        data = struct.pack("<I",0x70b9dc01) + TLObject.serialize_bytes(json.dumps(payload))
        return json.loads(client.call(data).data)

    assert work(a,op="people",q="reader")["items"][0]["id"] == b.me
    group = work(a,op="create",title="Engineering",members=[b.me])["peer"]
    room = t.InputPeerChat(-group)
    cursor = b.call(f.updates.GetStateRequest()).pts
    ack = a.call(f.messages.SendMessageRequest(room,"release",random_id=907))
    assert b.changes(cursor).new_messages[0].message == "release"
    history = b.call(f.messages.GetHistoryRequest(room,0,None,0,50,0,0,0))
    assert history.chats[0].title=="Engineering" and history.messages[0].message=="release"
    assert not history.chats[0].default_banned_rights.send_plain
    dialogs = b.call(f.messages.GetDialogsRequest(None,0,t.InputPeerEmpty(),20,0))
    assert dialogs.dialogs[0].unread_count==1
    assert b.call(f.messages.ReadHistoryRequest(room,history.messages[0].id)).pts_count==1
    assert b.changes(cursor+1).other_updates[0].max_id == history.messages[0].id
    assert work(b,op="groups")["items"][0]["unread"]==0
    assert work(a,op="search",q="release")["items"][0]["peer"]==group
    outsider=device(url,"outsider")
    assert not work(outsider,op="search",q="release")["items"]
    assert not outsider.call(f.messages.GetHistoryRequest(room,0,None,0,50,0,0,0)).messages
    print("PASS group history, dialogs, membership, search, unread and difference")
    b.call(f.messages.SendMessageRequest(room,"approved",random_id=908,
                                         reply_to=t.InputReplyToMessage(history.messages[0].id)))
    a.call(f.messages.EditMessageRequest(room, ack.id, message="release today"))
    b.call(f.messages.SendReactionRequest(room, history.messages[0].id, reaction=[t.ReactionEmoji("👍")]))
    rows = a.call(f.messages.GetHistoryRequest(room,0,None,0,50,0,0,0)).messages
    assert rows[0].reply_to.reply_to_msg_id == ack.id
    assert rows[1].message=="release today" and rows[1].reactions.results[0].count == 1
    print("PASS group replies, edits and reactions")
    cursor=b.call(f.updates.GetStateRequest()).pts
    try:
        b.call(f.messages.DeleteMessagesRequest([history.messages[0].id], revoke=True))
        raise AssertionError("revoked another member's message")
    except ValueError as e:
        assert "AUTHOR_REQUIRED" in str(e)
    assert a.call(f.messages.DeleteMessagesRequest([ack.id], revoke=True)).pts_count==1
    assert a.call(f.messages.DeleteMessagesRequest([ack.id], revoke=True)).pts_count==0
    assert b.changes(cursor).other_updates[0].messages==[history.messages[0].id]
    assert not work(b,op="search",q="release")["items"]
    assert a.call(f.messages.SendMessageRequest(room,"release",random_id=907)).id==ack.id
    assert not work(a,op="search",q="release")["items"]
    msg=a.send(b.me,"removed",920)
    cursor=second.call(f.updates.GetStateRequest()).pts
    a.call(f.messages.DeleteMessagesRequest([msg.id],revoke=False))
    assert second.changes(cursor).other_updates[0].messages==[msg.id]
    assert b.history(a.me).messages[0].message=="removed"
    assert second.history(b.me).messages[0].message!="removed"
    print("PASS local and author deletion, retry, search and peer-specific recovery")
