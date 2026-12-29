"""Run through tests/run.sh with a disposable migrated database."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, ExitStack
import json
import os
import socket
import subprocess
import time
import urllib.error
from provider import provider
from unittest.mock import patch
from chat import sign_in, Client, f, t, request

BIN = os.getenv("TG_BIN", "target/debug/tg-rs")


@contextmanager
def node(**options):
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        addr = '127.0.0.1:%d' % sock.getsockname()[1]
    env = dict(os.environ, TG_BIND=addr, **options)
    env.pop('TG_OPERATOR_URL', None)
    proc = subprocess.Popen([BIN], env=env)
    try:
        for _ in range(100):
            try:
                request('http://' + addr + '/ready')
                break
            except OSError:
                assert proc.poll() is None
                time.sleep(.05)
        else:
            raise RuntimeError('node did not become ready')
        yield 'http://' + addr, proc
    finally:
        proc.terminate()
        proc.wait(timeout=15)


def device(url, name):
    return Client(url, json.loads(subprocess.check_output([BIN, 'issue-local', name])))


def denied(func, code=401):
    try:
        func()
    except urllib.error.HTTPError as e:
        assert e.code == code, e
    else:
        raise AssertionError('expected denial')


def main():
    with ExitStack() as stack:
        front, identity = stack.enter_context(provider())
        corp, _ = stack.enter_context(node(**identity))

        def enroll(token):
            return json.loads(request(corp+'/v1/session', b'', {'Authorization': 'Bearer '+token,
                                                              'X-TG-Layer': '233'}))
        for bad in ['inactive', 'expired', 'wrong']:
            denied(lambda: enroll(bad))
        front.backend = corp
        with patch.dict(os.environ, dict(identity, TG_PUBLIC_CLIENT_ID='desktop')):
            employee = Client(corp, sign_in(identity['TG_ISSUER']))
        assert employee.call(f.updates.GetStateRequest()).pts == 0
        assert enroll('valid')['user_id'] == employee.me
        print('PASS device sign-in, HTTPS introspection, inactive, expired, wrong audience, provisioning')
        one, p1 = stack.enter_context(node())
        two, p2 = stack.enter_context(node())
        alice = device(one, 'alice')
        bob = device(two, 'bob')
        other = device(two, 'alice')
        eve = device(one, 'eve')
        assert alice.me == other.me
        assert not alice.call(f.contacts.SearchRequest('corporate', 5)).users
        employee.url = one
        denied(lambda: employee.changes(0))
        assert alice.call(f.contacts.SearchRequest('BO', 5)).users[0].id == bob.me
        assert bob.call(f.updates.GetStateRequest()).pts == 0
        with ThreadPoolExecutor(1) as pool:
            live = pool.submit(bob.changes, 0, 100, True)
            time.sleep(.2)
            assert not live.done()
            assert alice.send(bob.me, 'hello 👋', 1).id == 1
            assert live.result(timeout=3).state.pts == 1
        p1.kill()
        p1.wait()
        alice.url = eve.url = two
        assert alice.send(bob.me, 'hello 👋', 1).id == 1
        assert bob.history(alice.me).messages[0].message == 'hello 👋'
        assert not eve.history(alice.me).messages
        try:
            alice.send(bob.me, 'conflict', 1)
            raise AssertionError('accepted conflicting duplicate')
        except ValueError as e:
            assert 'RANDOM_ID_DUPLICATE' in str(e)
        with ThreadPoolExecutor(2) as pool:
            results = list(pool.map(lambda c: c.send(bob.me, 'twice', 2).id, [alice, other]))
            assert results == [2, 2]
            for n in range(3, 10):
                list(pool.map(lambda x: x[0].send(x[1], 'x'*300, n),
                              [(alice, bob.me), (bob, alice.me)]))
        batch = bob.changes(0, 2)
        assert batch.intermediate_state.pts == 2
        assert [m.message for m in batch.new_messages] == ['hello 👋', 'twice']
        assert bob.changes(2).state.pts == 16
        assert isinstance(bob.changes(16), t.updates.DifferenceEmpty)
        assert len(bob.history(alice.me, 3).messages) == 2
        assert other.changes(0).state.pts == 16
        _, packet = alice.frame(f.updates.GetStateRequest())
        denied(lambda: request(two + '/api', packet[:-1] + bytes([packet[-1] ^ 1])))
        request(two + '/api', packet)
        denied(lambda: request(two + '/api', packet))
        denied(lambda: request(two + '/api', b'x' * 30000), 413)
        p2.terminate()
        p2.wait()
        three, _ = stack.enter_context(node())
        p1.terminate()
        p1.wait()
        four, _ = stack.enter_context(node(TG_ROLE="api"))
        alice.url = four
        assert alice.call(f.updates.GetStateRequest()).pts == 16
        bob.url = alice.url = other.url = three
        assert bob.call(f.updates.GetStateRequest()).pts == 16
        assert len(bob.history(alice.me).messages) == 16
        other.call(f.auth.LogOutRequest())
        denied(lambda: other.changes(0))
        operator = dict(os.environ, DATABASE_URL=os.environ['TG_OPERATOR_URL'])
        subprocess.check_call([BIN, 'disable', str(alice.me)], env=operator)
        denied(lambda: alice.changes(0))
        subprocess.check_call([BIN, 'enable', str(alice.me)], env=operator)
        denied(lambda: alice.changes(0))
        assert device(three, 'alice').changes(0).state.pts == 16
        print('PASS cross-node messaging, retry, concurrent delivery, sync, replay, restart, revocation')


if __name__ == '__main__':
    main()
