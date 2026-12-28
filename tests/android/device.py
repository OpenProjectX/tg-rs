"""Launch a TLS test gateway and run the real Activity against three containers."""

from contextlib import ExitStack
from pathlib import Path
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from urllib.parse import urlsplit
import ssl, os, subprocess, time
from containers import services
from e2e import node
from tck import enroll, api, web

os.environ["TCK_UNIVERSAL"]="1"
with ExitStack() as stack:
    env, token = stack.enter_context(services())
    access_key=env.pop("TCK_KEY")
    url, _ = stack.enter_context(node(**env))
    alice = enroll(url, token("alice"))
    bob = enroll(url, token("bob"))
    api(
        url,
        "chats/" + str(alice["user_id"]),
        bob,
        dict(body="From the server", random_id=1),
    )
    cert = Path(env["SSL_CERT_FILE"])

    personal, _ = stack.enter_context(node(**env, TG_PROFILE="community"))
    class Gateway(BaseHTTPRequestHandler):
        upstream = url
        def log_message(self, *args):
            pass

        def do_GET(self):
            assert self.path.startswith("/v1/") or self.path in ("/api","/.well-known/openprojectx")
            payload=self.rfile.read(int(self.headers.get("Content-Length", 0)))
            if self.path=="/api" and pin.with_suffix(".offline").exists():
                self.send_error(503)
                return
            if self.path=="/v1/push/ntfy":
                try:
                    with web.get(self.upstream+self.path,headers={"Authorization":self.headers["Authorization"]},
                                 stream=True,timeout=75) as r:
                        self.send_response(r.status_code)
                        self.send_header("Content-Type","text/plain")
                        self.end_headers()
                        for event in r.iter_lines(chunk_size=1):
                            assert event in (b"open",b"keepalive",b"sync",b"revoked")
                            self.wfile.write(event+b"\n")
                            self.wfile.flush()
                            print("ntfy",event.decode(),flush=True)
                except (ssl.SSLEOFError,BrokenPipeError,ConnectionResetError):
                    pass
                return
            r = web.request(
                self.command,
                self.upstream + self.path,
                headers={
                    k: self.headers[k]
                    for k in ["Content-Type", "Authorization", "X-TG-Layer"]
                    if k in self.headers
                },
                data=payload,
                timeout=10,
            )
            if self.path == "/api":
                assert len(payload) >= 72 and "Authorization" not in self.headers
                print("MTProto", r.status_code, flush=True)
            self.send_response(r.status_code)
            self.send_header("Content-Length", str(len(r.content)))
            self.send_header(
                "Content-Type", r.headers.get("Content-Type", "application/json")
            )
            try:
                self.end_headers()
                self.wfile.write(r.content)
            except (ssl.SSLEOFError, BrokenPipeError, ConnectionResetError):
                # Teardown uninstalls the app while the hint connection may still be waiting.
                if not (self.path == "/v1/rpc" and payload[:4] == bytes.fromhex("02dcb970")):
                    raise

        do_POST = do_GET

    front = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Gateway))
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(cert, cert.with_name("key.pem"))
    front.socket = ctx.wrap_socket(front.socket, server_side=True)
    Thread(target=front.serve_forever, daemon=True).start()
    stack.callback(front.shutdown)
    class PersonalGateway(Gateway):
        upstream = personal

    community = stack.enter_context(ThreadingHTTPServer(("127.0.0.1",0),PersonalGateway))
    community.socket = ctx.wrap_socket(community.socket,server_side=True)
    Thread(target=community.serve_forever,daemon=True).start()
    stack.callback(community.shutdown)
    for p in [front.server_port, community.server_port, urlsplit(env["TG_ISSUER"]).port]:
        subprocess.run(
            ["adb", "reverse", "--no-rebind", f"tcp:{p}", f"tcp:{p}"], check=True
        )
        stack.callback(subprocess.run, ["adb", "reverse", "--remove", f"tcp:{p}"])
    pin = cert.with_name("pin")
    proc = stack.enter_context(
        subprocess.Popen(
            ["tests/android/smoke.sh"],
            env=dict(
                os.environ,
                TCK_ENDPOINT="https://127.0.0.1:" + str(front.server_port),
                TCK_COMMUNITY="https://127.0.0.1:" + str(community.server_port),
                TCK_KEY=access_key,
                TCK_CERT=str(cert),
                TCK_PIN=str(pin),
            ),
        )
    )
    for _ in range(1800):
        if pin.exists() or proc.poll() is not None:
            break
        time.sleep(0.5)
    assert pin.exists(), "no device code displayed"
    token.approve(pin.read_text())
    if os.getenv("TG_NTFY_URL"):
        for _ in range(600):
            if proc.poll() is not None:
                break
            if pin.with_suffix(".wake").exists():
                bob = enroll(url, token("bob"))
                api(url,"chats/"+str(alice["user_id"]),bob,dict(body="private-ntfy-test",random_id=441))
                break
            time.sleep(1)
    assert proc.wait(timeout=420) == 0
    alice = enroll(url, token("alice"))
    bob = enroll(url, token("bob"))
    assert (
        api(url, "chats/" + str(alice["user_id"]), bob)["messages"][-2 if os.getenv("TG_NTFY_URL") else -1]["body"]
        == "android-reply"
    )
    assert [m["body"] for m in api(url, "chats/" + str(alice["user_id"]), alice)["messages"]] == ["private-note"]
    room = next(d for d in api(url, "dialogs", bob)["dialogs"] if d["title"] == "Platform")
    assert [m["body"] for m in api(url,"chats/" + str(room["peer"]),bob)["messages"]] == ["group-note","offline-note"]
    print("PASS exactly one delivery across offline restart")
    print("PASS group delivered to second employee")
