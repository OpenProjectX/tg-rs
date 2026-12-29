"""Roll both API processes on the same loopback endpoint with a live session."""
import os
import socket
import subprocess
import time
from contextlib import ExitStack
from chat import request,f
from e2e import BIN,device

with socket.socket() as sock:
    sock.bind(("127.0.0.1",0))
    addr="127.0.0.1:"+str(sock.getsockname()[1])

url="http://"+addr
with ExitStack() as stack:
    def start():
        proc=subprocess.Popen([BIN],env=dict(os.environ,TG_ROLE="api",TG_REUSE_PORT="1",TG_BIND=addr))
        stack.callback(proc.wait,15)
        stack.callback(proc.terminate)
        for _ in range(100):
            assert proc.poll() is None
            try:
                if f"tg_process_id {proc.pid}" in request(url+"/metrics").decode():
                    return proc
            except OSError:
                pass
            time.sleep(.05)
        raise AssertionError("new replica unreachable")
    old=[start(),start()]
    user=device(url,"rolling")
    for n,proc in enumerate(old):
        proc.terminate()
        proc.wait(timeout=15)
        ack=user.send(user.me,"rolling",n+1)
        start()
        assert user.send(user.me,"rolling",n+1).id==ack.id
        assert user.call(f.updates.GetStateRequest()).pts==n+1
    assert len(user.history(user.me).messages)==2
    print("PASS two rolling replacements with original session, retries and no lost messages")
