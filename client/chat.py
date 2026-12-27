"""Reference client. Uses Telethon for TL and MTProto framing only."""
import argparse
import collections
import json
import getpass
import logging
import os
import secrets
import struct
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request

from telethon.crypto import AuthKey
from telethon.extensions import BinaryReader
from telethon.network.mtprotostate import MTProtoState
from telethon.tl import functions as f, types as t


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def request(url, data=None, headers=None):
    parsed = urllib.parse.urlsplit(url)
    if parsed.scheme != 'https' and not (parsed.scheme == 'http' and
                                        parsed.hostname in ['localhost', '127.0.0.1', '::1']):
        raise ValueError("HTTPS required")
    opener = urllib.request.build_opener(NoRedirect)
    with opener.open(urllib.request.Request(url, data, headers or {}), timeout=15) as r:
        return r.read()


def sign_in(server):
    issuer = os.environ['TG_ISSUER']
    client = os.environ['TG_PUBLIC_CLIENT_ID']
    config = json.loads(request(issuer.rstrip('/') + '/.well-known/openid-configuration'))
    if config['issuer'] != issuer or not issuer.startswith('https://'):
        raise ValueError("Unexpected issuer")

    def post(endpoint, **values):
        url = config[endpoint]
        if not url.startswith('https://'):
            raise ValueError("Insecure endpoint")
        body = urllib.parse.urlencode(dict(client_id=client, **values)).encode()
        return json.loads(request(url, body))

    code = post('device_authorization_endpoint', scope='openid tg.chat')
    print("Visit", code['verification_uri'], "and enter", code['user_code'])
    delay = max(1, code.get('interval', 5))
    deadline = time.monotonic() + code['expires_in']
    while time.monotonic() + delay < deadline:
        time.sleep(delay)
        try:
            token = post('token_endpoint', device_code=code['device_code'],
                         grant_type='urn:ietf:params:oauth:grant-type:device_code')
        except urllib.error.HTTPError as exc:
            if exc.code != 400:
                raise
            error = json.loads(exc.read())['error']
            if error == 'slow_down':
                delay += 5
            elif error != 'authorization_pending':
                raise ValueError(error) from exc
            continue
        if not server.startswith('https://'):
            raise ValueError("HTTPS required for sign-in")
        return json.loads(request(server + '/v1/session', b'', {
            'Authorization': 'Bearer ' + token['access_token'], 'X-TG-Layer': '233'}))
    raise TimeoutError('Sign-in expired')


class Client:
    def __init__(self, url, device):
        self.url = url
        self.me = device['user_id']
        self.state = MTProtoState(AuthKey(bytes.fromhex(device['auth_key'])),
                                  collections.defaultdict(lambda: logging.getLogger('tg')))
        self.state.id = device['session_id']
        self.state.salt = device['salt']

    def frame(self, rpc):
        data = bytes(rpc)
        mid = self.state._get_new_msg_id()
        header = struct.pack('<qii', mid, self.state._get_seq_no(True), len(data))
        return mid, self.state.encrypt_message_data(header + data)

    def call(self, rpc, wait=False):
        mid, frame = self.frame(rpc)
        data = request(self.url + '/api', frame, {'Content-Type': 'application/octet-stream',
                                                  'X-TG-Wait': '1' if wait else '0'})
        result = self.state.decrypt_message_data(data).obj
        if result.req_msg_id != mid:
            raise ValueError('Unexpected request ID')
        if result.error:
            raise ValueError(result.error.error_message)
        return BinaryReader(result.body).tgread_object()

    def send(self, to, text, random_id):
        return self.call(f.messages.SendMessageRequest(t.InputPeerUser(to, 0), text, random_id=random_id))

    def history(self, peer, before=0):
        return self.call(f.messages.GetHistoryRequest(t.InputPeerUser(peer, 0), before, None, 0, 50, 0, 0, 0))

    def changes(self, pts, limit=100, wait=False):
        return self.call(f.updates.GetDifferenceRequest(pts, None, 0, pts_limit=limit), wait)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--url', default='http://127.0.0.1:8080')
    login = parser.add_mutually_exclusive_group()
    login.add_argument('--ldap', metavar='USERNAME', help='direct LDAP sign-in at a trusted HTTPS server')
    login.add_argument('--local', help='development only, issue a local device via tg-rs')
    args = parser.parse_args()
    url = args.url.rstrip('/')
    if args.local:
        device = json.loads(subprocess.check_output([os.getenv('TG_BIN', 'target/debug/tg-rs'),
                                                     'issue-local', args.local]))
    elif args.ldap:
        origin = urllib.parse.urlsplit(url)
        if (origin.scheme != 'https' or not origin.hostname or origin.username is not None
                or origin.path or origin.query or origin.fragment):
            parser.error('--ldap requires a trusted HTTPS origin')
        if json.loads(request(url+'/v1/config')).get('auth') != 'ldap':
            parser.error('Server does not advertise LDAP sign-in')
        password = getpass.getpass(f'Work password for {args.ldap} at {url}: ')
        try:
            device = json.loads(request(url+'/v1/session/ldap',
                json.dumps(dict(username=args.ldap, password=password)).encode(),
                {'Content-Type': 'application/json', 'X-TG-Layer': '233'}))
        except urllib.error.HTTPError as exc:
            parser.error(f'Sign-in failed (HTTP {exc.code})')
        finally:
            del password
    else:
        device = sign_in(url)
    c = Client(url, device)
    print('Signed in as', c.me, 'until', time.ctime(device['expires_at']))
    print('find [name] | send ID text | history ID | sync | watch | quit')
    pts = 0
    while True:
        try:
            cmd, _, rest = input('> ').partition(' ')
            if cmd == 'find':
                for u in c.call(f.contacts.SearchRequest(rest, 100)).users:
                    print(u.id, repr(u.first_name))
            elif cmd == 'send':
                peer, text = rest.split(' ', 1)
                random_id = secrets.randbits(63)
                print('random_id', random_id)
                print('Accepted', c.send(int(peer), text, random_id).id)
            elif cmd == 'history':
                for m in reversed(c.history(int(rest)).messages):
                    print(m.id, m.from_id.user_id, repr(m.message))
            elif cmd in ('sync', 'watch'):
                while True:
                    diff = c.changes(pts, wait=cmd == 'watch')
                    for m in getattr(diff, 'new_messages', []):
                        print(m.id, m.from_id.user_id, '->', m.peer_id.user_id, repr(m.message))
                        pts = m.id
                    if isinstance(diff, t.updates.DifferenceSlice):
                        continue
                    if cmd == 'sync':
                        break
            elif cmd == 'quit':
                c.call(f.auth.LogOutRequest())
                break
        except KeyboardInterrupt:
            print()
        except EOFError:
            break
        except (ValueError, OSError) as exc:
            print(str(exc))


if __name__ == '__main__':
    main()
