> **Earlier design proposal.** The shipped MVP uses PostgreSQL, HTTP MTProto, direct messages and polling with notification hints. See the [current README](../README.md) for implemented scope and verified tests.

# Highly available instant messaging server

Use a single write region with three availability zones. **A send succeeds when a majority has durably committed the conversation event and its delivery work.** A slow recipient, disconnected phone, or push provider never holds up that acknowledgement. Clients recover missed updates from durable history.

This design covers direct messages, groups, broadcast channels and multiple devices per account. It assumes the service can read message content. End-to-end encryption would require separate device identity, key management and history recovery decisions. Voice and video are out of scope.

## Proposed service objectives

| Measure | Initial target | Measurement boundary |
|---|---|---|
| Send availability | 99.99% monthly | Valid, authorized, within-quota sends acknowledged within 2 seconds, including retries with the same ID |
| Send latency | p99 under 100 ms | Gateway receives complete frame to durable ACK queued, in region |
| Online delivery | p99 under 250 ms | Ingress to recipient socket write for healthy connected devices in direct and small group chats |
| One zone lost | Zero acknowledged event loss | Surviving majority retains committed history |
| Reconnect | 99% within 60 seconds | Affected clients with working networks after one zone fails |

Count infrastructure overload rejections as failures. Measure client-observed latency separately. These are test targets, with no measured results yet. A regional outage can stop writes. If regional loss must also have zero data loss, select a synchronous multi-region quorum and remeasure latency before committing to these objectives.

## Components and ownership

```mermaid
flowchart LR
    C[Devices] <-->|WebSocket over TLS| G[Gateway pool]
    G -->|send| W[Conversation writers]
    W -->|serializable transaction| D[(Replicated SQL)]
    D -->|outbox| F[Delivery workers]
    F -->|user inbox updates| D
    F -->|batch by gateway| G
    F --> P[Mobile push]
    G <-->|leased device routes| R[(Ephemeral directory)]
    F -->|route lookup| R
    C <-->|HTTPS sync| S[Sync API]
    S -->|inbox and history| D
    C <-->|signed media upload and download| M[Object storage and CDN]
```

Start with three Rust deployments. Combine writers and sync in one API deployment with separate resource pools. Run gateways and delivery workers independently. Use Tokio for asynchronous I/O, bounded channels for work queues and pooled internal RPC connections. Place replicas of each deployment across all zones behind health-checked load balancers.

- **Gateways** own live sockets, authentication state, flow control and local channel subscriptions. Any healthy gateway accepts reconnects. Store device routes with a connection generation and lease expiry. A late disconnect can remove only its own generation.
- **Conversation writers** route by a stable hash of conversation ID for cache locality and batching. The database enforces order even during routing changes. No correctness dependency on a distributed cache lock.
- **Storage** uses distributed SQL with serializable transactions and consensus replication. Require three voting copies per range, one per zone, durable majority writes and strongly consistent recovery reads. Verify placement for metadata and indexes too. Benchmark a candidate such as CockroachDB with the actual schema.
- **Delivery workers** claim durable outbox entries with expiring leases. Start without a separate broker. Add a partitioned stream if independent consumers or replay traffic justify it. Publish from the outbox and tolerate duplicate publishes.
- **Ephemeral directory** maps account and device to gateways. Redis is an option. Presence and typing are best effort. Lose the directory and gateways repopulate it while clients use sync.

## Durable data

Logical keys below omit tenant prefixes. Hash partition by the first identifier and range scan by sequence within each partition. Avoid a global increasing timestamp index.

| Record | Key | Important fields |
|---|---|---|
| Conversation | conversation_id | last_seq, membership_version, mode |
| Membership interval | conversation_id, user_id, joined_seq | left_seq exclusive, role |
| Event | conversation_id, seq | event_id, actor, kind, payload or media reference, committed time |
| Send result | conversation_id, actor, client_msg_id | request fingerprint, event_id, seq |
| Outbox | bucket, conversation_id, seq | audience version, next attempt, lease token, lease expiry |
| User state | user_id | last_change, minimum retained cursor |
| Inbox | user_id, conversation_id | latest visible seq, read_through, folder state |
| Sync change | user_id, change_number | conversation_id, latest visible seq, change kind |
| Device | user_id, device_id | last confirmed sync cursor, session generation |

Use random client IDs persisted before the first send. Retain send results for at least the supported retry window, for example seven days. After expiry require reconciliation before resubmission. Retain membership history for pending delivery and access checks. Use ordered edits, deletes and removal events so clients can advance past deleted content. Define retention and deletion rules before production.

## Sending and receiving

1. The client submits `Send(conversation_id, client_msg_id, body)`. The gateway verifies the session, enforces size and rate limits, and derives the actor from the authenticated session. Upload large attachments separately and validate ownership and readiness.
2. In one serializable transaction, return any prior result for the same actor and ID after checking the fingerprint. Reject reuse with different content. Check membership and posting rights, increment the conversation sequence, insert the event, send result and outbox entry. Membership changes serialize through the same conversation row. Retry transaction conflicts with bounded backoff.
3. After commit, return `Accepted(client_msg_id, event_id, seq)`. If the response disappears, retry with the original ID. A timeout means the outcome is unknown. Never issue an accepted response for a queued, uncommitted request.
4. A worker resolves the audience at the event sequence, including the sender's other devices. For each ordinary inbox, atomically advance the high-water mark, increment the user's change counter and append a sync change. Ignore stale high-water marks. An advance to 43 covers any missing events through 43. Process membership removals separately as durable changes even if a later message has arrived.
5. Batch live notifications by gateway and try mobile push for offline devices. Use opaque hints where content access may have changed. Recheck authorization before serving content. Complete outbox work after durable projection and notification attempts. Fence completion with the lease token. Retry failed projections, alert on persistent failures and retain repairable work.
6. Clients deduplicate by conversation and sequence, apply contiguous events and fetch gaps. A device delivery receipt follows local persistence. A read receipt advances a separate monotonic user watermark. Neither is implied by acceptance.

**Ordering is per conversation.** Network delivery can repeat or arrive out of order. There is no global order across chats. For example, if event 43 arrives before 42, fetch the authorized range after 41 and apply both in order. Return skip markers or a new authorized starting position for inaccessible intervals.

## Reconnect and catch-up

Register the live route first and buffer incoming hints within a bounded limit. Request `Sync(after_cursor, limit)` against a consistent user change snapshot. Page through its fixed upper bound, fetch changed conversations by sequence and persist changes locally before advancing the cursor. Merge buffered hints by sequence. If the buffer overflows, repeat sync. Periodically reconcile while connected so a dropped final notification cannot leave a client stale indefinitely.

For expired cursors, return a paginated inbox snapshot with its matching cursor, then replay later changes. Maintain independent device cursors. A newly committed event may still be waiting in the outbox when sync runs. Its later inbox transaction creates a fresh change number, so it cannot be skipped by an earlier cursor.

## Keeping large conversations affordable

| Workload | Delivery policy | Main constraint |
|---|---|---|
| Direct and small groups | Write each member's inbox and notify online devices | User projection writes |
| Broadcast channels | Write once, notify subscribed gateways once each, expand locally | Network and active subscribers |
| Very busy conversation | Batch ordered appends in one transaction, allocate a contiguous sequence range | Single conversation serialization |

For channels, maintain a durable per-user subscription list and compare subscribed channel heads in batches on reconnect and periodically. Fetch only changed ranges. Membership changes still update the affected user's subscription list and sync feed. Use gateway subscription leases for live routing. Avoid per-subscriber writes and per-event offline push for broadcasts. Coalesce unread hints and push summaries.

Choose mode from measured member count, send rate and online fraction. Pin the mode on each outbox item. During transition record a cutover sequence, refresh subscriptions and reconcile history across the boundary. A single extremely busy conversation cannot scale by adding random write partitions while preserving strict order. Apply per-room limits when batching reaches its measured ceiling.

## Capacity worksheet

Run `python3 capacity.py --help` to vary the assumptions. The baseline models one million concurrent sockets, 50,000 peak sends/s, 10,000 average sends/s and 1 KiB events. It assumes six inbox updates and four live device deliveries per send on average.

| Resource | Baseline estimate |
|---|---:|
| Peak inbox updates | 300,000/s |
| Peak live device deliveries | 200,000/s |
| Peak delivery payload | 1.638 Gbit/s |
| Daily event payload | 0.885 TB logical, 2.654 TB with three copies |
| Socket memory at 32 KiB per device | 30.5 GiB fleet-wide |
| Heartbeat exchanges at 30 s intervals | 33,333/s |
| Reconnects after losing one zone over 60 s | 5,556/s on average |

At an assumed safe budget of 50,000 sockets per gateway, two surviving zones need ten gateways each. **30 gateways is a socket-count floor.** Size each zone for half of peak traffic using the largest requirement across sockets, TLS handshakes, CPU, memory and bandwidth, then add rollout and burst reserve. Jitter heartbeats and reconnects. Include authentication and sync reads in recovery tests.

The model excludes protocol overhead, media, indexes, change feeds, compaction, backups and replication traffic. One inbox update can require several row writes. Benchmark write amplification before sizing storage. At 100 online deliveries per send, payload alone reaches 40.96 Gbit/s. Measure fan-out distribution and bursts as well as average send rate.

## Failure handling and release gates

| Injected condition | Expected behavior and verification |
|---|---|
| Kill a gateway after commit, before ACK | Retry returns the original sequence. Count exactly one durable event. |
| Isolate one zone | Minority cannot acknowledge writes. Verify all prior accepted IDs on the majority and time reconnects. |
| Lose quorum | Reject or time out writes, keep pending IDs on devices, reconcile after recovery. |
| Crash a worker halfway through fan-out | Lease expires, replay completes missing inboxes, no cursor regression or duplicated visible event. |
| Flush route directory or drop live hints | Rebuild leases and verify periodic sync catches the last missed message. |
| Stall a client or push provider | Bound queued bytes per socket, drop typing first, disconnect slow clients for resync, isolate push capacity. |
| Backlog grows faster than workers drain it | Track oldest outbox age and free space. Throttle bulk senders before storage exhaustion and reserve capacity for recovery. |
| Lose the region | Fence old writers before promoting a restored or asynchronous copy. Reconcile accepted IDs against surviving data and report the loss window. |

Load test with open-loop arrivals, realistic group sizes, skewed hot rooms, multi-device users and offline catch-up. Run peak load through a zone failure and a rolling deployment. Verify the objectives above and compare accepted IDs with durable history after every run. Track p50/p95/p99 by chat type, transaction retries, quorum latency, per-room queue depth, projection lag, socket buffer bytes, sync lag and reconnect success. Avoid user IDs as metric labels.

Before launch, test encrypted backup restoration and point-in-time recovery in isolation. Agree on regional recovery time, acceptable regional data loss, retention, maximum group sizes and end-to-end encryption requirements. These decisions affect placement, storage cost and protocol compatibility.
