"""Offline HTTPS identity fixture. No production credentials or network access."""
import base64
import http.server
import json
import urllib.request
import ssl
import subprocess
import tempfile
import threading
import time
import urllib.parse
from contextlib import contextmanager


@contextmanager
def provider():
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def reply(self, data, status=200):
            self.send_response(status)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(json.dumps(data).encode())))
            self.end_headers()
            self.wfile.write(json.dumps(data).encode())

        def do_GET(self):
            assert self.path == '/.well-known/openid-configuration'
            self.reply(dict(issuer=url, device_authorization_endpoint=url+'/device',
                            token_endpoint=url+'/token'))

        def do_POST(self):
            data = urllib.parse.parse_qs(self.rfile.read(int(self.headers['Content-Length'])).decode())
            if self.path == '/v1/session':
                req = urllib.request.Request(server.backend + '/v1/session', b'', {
                    'Authorization': self.headers['Authorization'], 'X-TG-Layer': self.headers['X-TG-Layer']})
                with urllib.request.urlopen(req, timeout=10) as result:
                    self.reply(json.loads(result.read()))
            elif self.path == '/device':
                assert data['scope'] == ['openid tg.chat']
                self.reply(dict(device_code='test-device', verification_uri=url, user_code='TEST',
                                interval=1, expires_in=60))
            elif self.path == '/token':
                assert data['device_code'] == ['test-device']
                self.reply(dict(access_token='valid'))
            elif self.path == '/introspect':
                assert self.headers['Authorization'] == 'Basic ' + base64.b64encode(b'backend:test').decode()
                token = data['token'][0]
                self.reply(dict(active=token != 'inactive', sub='employee', preferred_username='corporate',
                                iss=url, scope='openid tg.chat', aud='wrong' if token == 'wrong' else 'im',
                                exp=int(time.time()) + (60 if token != 'expired' else -1)))
            else:
                self.send_error(404)

    with tempfile.TemporaryDirectory() as tmp:
        key, cert = tmp + '/key.pem', tmp + '/cert.pem'
        subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
                        '-keyout', key, '-out', cert, '-subj', '/CN=localhost',
                        '-addext', 'subjectAltName=IP:127.0.0.1',
                        '-addext', 'basicConstraints=critical,CA:FALSE'], check=True,
                       stderr=subprocess.DEVNULL)
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.load_cert_chain(cert, key)
        with http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler) as server:
            url = 'https://127.0.0.1:%d' % server.server_port
            server.socket = ctx.wrap_socket(server.socket, server_side=True)
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                yield server, dict(TG_LOCAL_ONLY='0', TG_ISSUER=url, TG_INTROSPECTION_URL=url+'/introspect',
                           TG_AUDIENCE='im', TG_CLIENT_ID='backend', TG_CLIENT_SECRET='test',
                           SSL_CERT_FILE=cert)
            finally:
                server.shutdown()
