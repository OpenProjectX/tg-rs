"""Concurrent two-node fan-in correctness check. No throughput claims."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from threading import Barrier
from time import monotonic
from e2e import node, device

with ExitStack() as stack:
    urls = [stack.enter_context(node())[0] for _ in range(2)]
    receiver = device(urls[0], 'inbox')
    senders = [device(urls[i % 2], f'sender{i}') for i in range(12)]
    barrier = Barrier(len(senders))

    def produce(c):
        barrier.wait(timeout=10)
        for seq in range(1, 21):
            assert c.send(receiver.me, f'{c.me}/{seq}', seq).id == seq

    with ThreadPoolExecutor(len(senders)) as workers:
        start = monotonic()
        list(workers.map(produce, senders))
        elapsed = monotonic() - start
    messages = []
    while len(messages) < 240:
        page = receiver.changes(len(messages)).new_messages
        assert page
        messages.extend(page)
    assert [m.id for m in messages] == list(range(1, 241))
    assert {m.message for m in messages} == {f'{s.me}/{n}' for s in senders for n in range(1, 21)}
    print(f'PASS two-node fan-in, 12 senders, 240 contiguous messages in {elapsed:.2f}s')
