"""Local TLS SMTP submission and authenticated HTTPS SMS, without external recipients."""
import json
import re
import socketserver
import ssl
import subprocess
import tempfile
import threading
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from urllib.error import HTTPError
from e2e import node
from chat import request

codes = {}


class Mail(socketserver.StreamRequestHandler):
    def handle(self):
        self.wfile.write(b"220 localhost ESMTP\r\n")
        for line in self.rfile:
            if line.startswith(b"EHLO"):
                self.wfile.write(b"250-localhost\r\n250 AUTH PLAIN\r\n")
            elif line.startswith(b"AUTH PLAIN"):
                self.wfile.write(b"235 authenticated\r\n")
            elif line.startswith(b"DATA"):
                self.wfile.write(b"354 send\r\n")
                content = b"".join(iter(self.rfile.readline, b".\r\n"))
                codes["email"] = re.search(rb"code is (\d{6})", content)[1].decode()
                self.wfile.write(b"250 queued\r\n")
            elif line.startswith(b"QUIT"):
                self.wfile.write(b"221 bye\r\n")
                return
            else:
                self.wfile.write(b"250 OK\r\n")


class Sms(BaseHTTPRequestHandler):
    def do_POST(self):
        assert self.headers["Authorization"] == "Bearer test-token"
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert data["to"] == "+12025550123"
        codes["phone"] = re.search(r"code is (\d{6})", data["text"])[1]
        self.send_response(202)
        self.end_headers()


def post(url, route, **body):
    try:
        return json.loads(request(url + "/v1/session/" + route, json.dumps(body).encode(),
                                  {"Content-Type": "application/json", "X-TG-Layer": "233"}))
    except HTTPError as err:
        return err.code


with tempfile.TemporaryDirectory() as directory, socketserver.ThreadingTCPServer(("127.0.0.1",0), Mail) as smtp, HTTPServer(("127.0.0.1",0),Sms) as sms:
    cert, key = str(Path(directory)/"cert.pem"), str(Path(directory)/"key.pem")
    subprocess.run(["openssl","req","-x509","-newkey","rsa:2048","-nodes","-days","1","-subj","/CN=localhost","-addext","basicConstraints=critical,CA:FALSE","-addext","subjectAltName=DNS:localhost,IP:127.0.0.1","-keyout",key,"-out",cert],check=True,stderr=subprocess.DEVNULL)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(cert,key)
    for server in (smtp,sms):
        server.socket = ctx.wrap_socket(server.socket,server_side=True)
        threading.Thread(target=server.serve_forever,daemon=True).start()
    env = dict(SSL_CERT_FILE=cert, TG_SMTP_HOST="localhost", TG_SMTP_PORT=str(smtp.server_address[1]), TG_SMTP_USER="mailer",
               TG_SMTP_PASSWORD="fixture", TG_SMTP_FROM="mailer@example.org",
               TG_SMS_URL=f"https://127.0.0.1:{sms.server_port}/send",TG_SMS_TOKEN="test-token")
    with node(**env) as (enterprise,_):
        assert post(enterprise,"code",method="email",address="me@example.org")==400
    with node(TG_PROFILE="community",**env) as (one,_),node(TG_PROFILE="community",**env) as (two,_):
        config=json.loads(request(one+"/.well-known/openprojectx"))
        assert config["email_code"] and config["phone_code"]
        for method,address in [("email","me@example.org"),("phone","+12025550123")]:
            ticket=post(one,"code",method=method,address=address)["challenge"]
            assert post(two,"code",method=method,address=address)==429
            assert post(two,"verify",challenge=ticket,code="abcdef")==401
            with ThreadPoolExecutor(2) as pool:
                results=list(pool.map(lambda url:post(url,"verify",challenge=ticket,code=codes[method]),[one,two]))
            assert results.count(401)==1 and any(isinstance(r,dict) and r["user_id"] for r in results)
        ticket=post(two,"code",method="email",address="other@example.org")["challenge"]
        for _ in range(5):
            assert post(one,"verify",challenge=ticket,code="abcdef")==401
        assert post(two,"verify",challenge=ticket,code=codes["email"])==401
    print("PASS TLS SMTP, HTTPS SMS, enterprise isolation, single use, retry and attempt limits")
